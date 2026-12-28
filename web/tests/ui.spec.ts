import fs from "node:fs"
import os from "node:os"
import path from "node:path"

import {
  expect,
  test,
  type APIRequestContext,
  type Page,
} from "@playwright/test"

const SCREENS = ["chat", "diff", "subagents", "undo"] as const

async function open(
  page: Page,
  route: string,
  { demo = false }: { demo?: boolean } = {}
) {
  await page.goto(`${demo ? "/?demo=1" : "/"}#/${route}`)
  await expect(page.getByTestId("top-bar")).toBeVisible()
  await page.evaluate(() => document.fonts.ready)
}

/** Whether a Laboratory tab is inside the visible part of its own scroll container. */
async function tabFullyVisible(page: Page, tab: string): Promise<boolean> {
  return page.evaluate((id) => {
    const scroll = document.querySelector<HTMLElement>(
      '[data-testid="lab-tab-scroll"]'
    )
    const active = document.querySelector<HTMLElement>(
      `[data-testid="lab-tab-${id}"]`
    )
    if (!scroll || !active) {
      return false
    }
    const view = scroll.getBoundingClientRect()
    const item = active.getBoundingClientRect()
    return item.left >= view.left - 1 && item.right <= view.right + 1
  }, tab)
}

function collectErrors(page: Page): string[] {
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (message.type() === "error") {
      errors.push(message.text())
    }
  })
  return errors
}

/** The fixture publishes the disposable project root it really serves. */
function e2eProjectRoot(): string {
  const port = process.env.PORT ?? "4173"
  return fs
    .readFileSync(
      path.join(os.tmpdir(), `harness-webui-e2e-root-${port}.txt`),
      "utf8"
    )
    .trim()
}

async function createRun(
  request: APIRequestContext,
  message: string
): Promise<{ run_id: string }> {
  const response = await request.post("/api/v1/runs", {
    headers: {
      "Content-Type": "application/json",
      "Idempotency-Key": `ui-${Date.now()}-${Math.random().toString(36).slice(2)}`,
      "X-Harness-CSRF": "1",
    },
    data: { message },
  })
  expect(response.status()).toBe(202)
  return (await response.json()) as { run_id: string }
}

/** Creates an empty dialogue; turns are appended to this id, never to a run id. */
async function createDialogue(request: APIRequestContext): Promise<string> {
  const response = await request.post("/api/v1/sessions", {
    headers: {
      "Content-Type": "application/json",
      "X-Harness-CSRF": "1",
    },
    data: {},
  })
  expect(response.status()).toBe(201)
  return ((await response.json()) as { session_id: string }).session_id
}

async function createDialogueRun(
  request: APIRequestContext,
  sessionId: string,
  message: string
): Promise<{ run_id: string; session_id: string }> {
  const response = await request.post("/api/v1/runs", {
    headers: {
      "Content-Type": "application/json",
      "Idempotency-Key": `ui-${Date.now()}-${Math.random().toString(36).slice(2)}`,
      "X-Harness-CSRF": "1",
    },
    data: { message, session_id: sessionId },
  })
  expect(response.status()).toBe(202)
  return (await response.json()) as { run_id: string; session_id: string }
}

type DialogueDetail = {
  session_id: string
  turn_count: number
  status: string
  legacy: boolean
  turns: Array<{ run_id: string; session_id: string }>
}

async function getDialogue(
  request: APIRequestContext,
  sessionId: string
): Promise<DialogueDetail> {
  const response = await request.get(
    `/api/v1/sessions/${encodeURIComponent(sessionId)}`
  )
  expect(response.ok()).toBe(true)
  return (await response.json()) as DialogueDetail
}

/** Polls the real API until the run reaches a terminal status; the UI tests assert its artifact. */
async function waitRun(
  request: APIRequestContext,
  runId: string,
  status = "completed"
): Promise<void> {
  for (let attempt = 0; attempt < 400; attempt += 1) {
    const response = await request.get(`/api/v1/runs/${runId}`)
    if (response.ok()) {
      const body = (await response.json()) as { status: string }
      if (body.status === status) {
        return
      }
      if (body.status !== "running") {
        throw new Error(
          `run ${runId} ended as ${body.status}, wanted ${status}`
        )
      }
    }
    await new Promise((resolve) => setTimeout(resolve, 50))
  }
  throw new Error(`run ${runId} never reached ${status}`)
}

test.describe("shell and navigation", () => {
  test("all four screens render without console errors", async ({ page }) => {
    const errors = collectErrors(page)

    for (const screen of SCREENS) {
      await open(page, screen)
      await expect(page.getByTestId(`screen-${screen}`)).toBeVisible()
      expect(await page.locator("html").getAttribute("lang")).toBe("ru")
    }
    expect(errors).toEqual([])
  })

  test("top navigation switches screens and marks the active one", async ({
    page,
  }) => {
    await open(page, "chat")
    await page.getByTestId("nav-diff").click()
    await expect(page.getByTestId("screen-diff")).toBeVisible()
    await expect(page.getByTestId("nav-diff")).toHaveAttribute(
      "aria-current",
      "page"
    )

    await page.getByTestId("nav-subagents").click()
    await expect(page.getByTestId("screen-subagents")).toBeVisible()

    await page.getByTestId("nav-undo").click()
    await expect(page.getByTestId("screen-undo")).toBeVisible()

    await page.getByTestId("nav-chat").click()
    await expect(page.getByTestId("screen-chat")).toBeVisible()
  })

  test("legacy promotion link opens the read-only Laboratory review", async ({
    page,
  }) => {
    const errors = collectErrors(page)
    await open(page, "promotion")
    await expect(page.getByTestId("laboratory-workspace")).toBeVisible()
    await expect(page.getByTestId("lab-review")).toBeVisible()
    await expect(page.getByText("Review/approve остаётся owner-gated")).toBeVisible()
    await expect(page.getByTestId("nav-laboratory")).toHaveAttribute(
      "aria-current",
      "page"
    )
    expect(errors).toEqual([])
  })

  test("legacy promotion and pilot deep links keep their Laboratory context", async ({
    page,
  }) => {
    const errors = collectErrors(page)
    await open(page, "promotion/legacy-run")
    await expect(page.getByTestId("lab-legacy-promotion")).toBeVisible()
    await expect(page.getByTestId("lab-audit-selection")).toContainText(
      "legacy-run"
    )
    await open(page, "pilot/legacy-run")
    await expect(page.getByTestId("screen-pilot")).toBeVisible()
    await expect(page.getByTestId("lab-pilot-empty")).toBeVisible()
    await expect(page).toHaveURL(/#\/pilot\/legacy-run/)
    expect(errors).toEqual([])
  })

  test("laboratory tabs deep-link to real read-only data", async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, "laboratory")
    await expect(page.getByTestId("screen-laboratory")).toBeVisible()
    await expect(page.getByTestId("lab-overview")).toBeVisible()
    await expect(page.getByText("Owner gate · BLOCKED")).toBeVisible()
    await expect(page.getByTestId("nav-laboratory")).toHaveAttribute(
      "aria-current",
      "page"
    )

    for (const [tab, panel] of [
      ["experiments", "lab-experiments-empty"],
      ["candidates", "lab-candidates-empty"],
      ["quarantine", "lab-quarantine-empty"],
      ["pilot", "lab-pilot-empty"],
      ["review", "lab-review"],
    ] as const) {
      await page.getByTestId(`lab-tab-${tab}`).click()
      await expect(page.getByTestId(panel)).toBeVisible()
      await expect(page).toHaveURL(new RegExp(`#/laboratory/${tab}`))
    }
    expect(errors).toEqual([])
  })

  test("a candidate review renders its diff without any approve control", async ({
    page,
  }) => {
    const errors = collectErrors(page)
    const candidate = {
      run: "ui-lab-run",
      title: "LAB-R01 review fixture",
      task: "review the candidate",
      created_at: "2026-11-12T02:43:10Z",
      candidate_id: "candidate-1",
      baseline_id: "baseline-1",
      review_id: "review-1",
      verdict: "PASS",
      acceptable: true,
      high_risk: [],
      acceptance: { status: "no", problems: [] },
    }
    const review = {
      ...candidate,
      root: ".",
      baseline_sha256: "a".repeat(64),
      candidate_sha256: "b".repeat(64),
      manifest_sha256: "c".repeat(64),
      instructions_sha256: "d".repeat(64),
      diff_sha256: "e".repeat(64),
      evidence_digest: "f".repeat(64),
      changes: ["AGENTS.md"],
      diff: "--- a/AGENTS.md\n+++ b/AGENTS.md\n@@ -1,1 +1,2 @@\n old line\n+new laboratory line\n",
      gate: {
        verdict: "PASS",
        pass: true,
        suite_id: "lab-r01-suite",
        suite_version: "1.0.0",
        suite_sha256: null,
        baseline_results_sha256: null,
        candidate_results_sha256: null,
        report_sha256: null,
        unmeasured: [],
        problems: [],
      },
      evidence: [
        {
          kind: "diff",
          path: "runs/ui-lab-run/promotion/diff.patch",
          sha256: "a".repeat(64),
          bytes: 42,
        },
      ],
      owner: "owner",
    }
    await page.route("**/api/v1/laboratory/reviews", (route) =>
      route.fulfill({ json: { reviews: [candidate] } })
    )
    await page.route("**/api/v1/laboratory/reviews/ui-lab-run", (route) =>
      route.fulfill({ json: { review } })
    )
    await open(page, "laboratory/candidates/ui-lab-run")
    await expect(page.getByTestId("lab-candidate-detail")).toBeVisible()
    await expect(page.getByText("Продвижение недоступно")).toBeVisible()
    await expect(page.getByTestId("diff-hunk")).toBeVisible()
    await expect(page.getByText("new laboratory line")).toBeVisible()
    await expect(
      page.getByRole("button", { name: /approve|reject|одобр|отклон/i })
    ).toHaveCount(0)
    expect(errors).toEqual([])
  })
})

test.describe("real API mode", () => {
  // The stack is shared by the whole file, so a test that edits a fixture file must not decide
  // what the next test sees, regardless of scheduling order.
  test.afterEach(() => {
    fs.writeFileSync(
      path.join(e2eProjectRoot(), "known.txt"),
      "alpha\nbeta\ngamma\n"
    )
  })

  test("mode card returns from Full Auto to Manual without a password", async ({
    page,
    request,
  }) => {
    // The live fixture has no owner store, so Full Auto is unavailable here. Mock only the first
    // overview read to the state the owner sees after `mode init`; the switch itself still goes
    // through the real server, which never needs a password for Manual.
    const current = await request.get("/api/v1/laboratory/overview")
    expect(current.ok()).toBeTruthy()
    const overview = (await current.json()) as Record<string, unknown>
    const mode = overview.improvement_mode as Record<string, unknown>
    const fullAuto = {
      ...overview,
      improvement_mode: {
        ...mode,
        mode: "FULL_AUTO",
        state: "active",
        configured: true,
        reason: "OWNER_AUTH_CONFIGURED",
        detail: "Full Auto включён владельцем",
      },
    }
    let firstOverviewRead = true
    await page.route("**/api/v1/laboratory/overview", async (route) => {
      if (route.request().method() === "GET" && firstOverviewRead) {
        firstOverviewRead = false
        await route.fulfill({ json: fullAuto })
        return
      }
      await route.continue()
    })

    await open(page, "laboratory")
    const card = page.getByTestId("improvement-mode")
    await expect(card).toContainText("Режим улучшения · Full Auto")
    await expect(page.getByTestId("mode-manual")).toBeEnabled()
    await expect(page.getByTestId("mode-full-auto")).toBeDisabled()

    const posted = page.waitForRequest(
      (request) =>
        request.url().includes("/api/v1/improvement/mode") &&
        request.method() === "POST"
    )
    await page.getByTestId("mode-manual").click()
    const body = JSON.parse((await posted).postData() ?? "{}") as {
      mode?: string
      password?: string
    }
    expect(body.mode).toBe("MANUAL")
    expect(body.password).toBe("")

    // The reload after the switch reads the real status: Manual is active, Full Auto unavailable.
    await expect(page.getByTestId("mode-manual")).toBeDisabled()
    await expect(page.getByTestId("mode-full-auto")).toBeDisabled()
    await expect(card).toContainText("Режим улучшения · Manual")
  })

  test("a saved run is restored on reload with real steps and status", async ({
    page,
    request,
  }) => {
    const message = `E2E restore ${Date.now()}: прочитай AGENTS.md`
    const run = await createRun(request, message)

    await open(page, "chat")
    const session = page.getByTestId(`session-${run.run_id}`)
    await expect(session).toBeVisible()
    expect(await session.getAttribute("title")).toContain("E2E restore")
    await expect(page.getByTestId("run-status")).toContainText("готово")
    await expect(
      page
        .getByTestId("message-feed")
        .getByText(/Готово: прочитал AGENTS\.md, ничего не менял/)
    ).toBeVisible()

    const tool = page.getByTestId("tool-card").first()
    await expect(tool).toBeVisible()
    await tool.getByRole("button").first().click()
    await expect(page.getByText("live output")).toBeVisible()

    await page.reload()
    await expect(page.getByTestId("top-bar")).toBeVisible()
    await page.getByTestId(`session-${run.run_id}`).click()
    await expect(page.getByTestId("run-status")).toContainText("готово")
    await expect(page.getByTestId("tool-card").first()).toBeVisible()
  })

  test("composer starts a real run and shows SSE steps", async ({ page }) => {
    await open(page, "chat")
    await expect(page.getByTestId("backend-badge")).toContainText("live")

    await page
      .getByTestId("composer-input")
      .fill("Прочитай AGENTS.md для UI-проверки")
    await page.getByTestId("composer-send").click()

    await expect(page.getByTestId("run-status")).toContainText("готово", {
      timeout: 20_000,
    })
    await expect(page.getByTestId("tool-card").first()).toBeVisible()
    await expect(
      page.getByTestId("message-feed").getByText(/Готово: прочитал AGENTS\.md/)
    ).toBeVisible()
    await expect(page.getByText(/API v1 · \d+ событий/).first()).toBeVisible()
  })

  test("live mode never substitutes demo steps while the run detail loads", async ({
    page,
    request,
  }) => {
    const run = await createRun(request, "Покажи загрузку запуска")

    // Keep the real list and SSE, but hold the selected run's detail long enough to observe the
    // state a slow disk or a slow network produces. The old fallback rendered demoSession here.
    await page.route(/\/api\/v1\/runs\/[^/]+$/, async (route) => {
      if (route.request().method() === "GET") {
        await new Promise((resolve) => setTimeout(resolve, 4000))
      }
      await route.continue()
    })

    await open(page, "chat")
    const session = page.getByTestId(`session-${run.run_id}`)
    await expect(session).toBeVisible()
    await session.click()

    await expect(page.getByTestId("detail-loading")).toBeVisible()
    await expect(page.getByTestId("message-feed")).toHaveCount(0)
    await expect(
      page.getByText(
        "Демо-подтверждение: решение не применяется, команда не запускается."
      )
    ).toHaveCount(0)
  })

  test("a delayed detail response for a previous selection cannot overwrite the current run", async ({
    page,
    request,
  }) => {
    const stamp = Date.now()
    const first = await createRun(request, `Первый запуск ${stamp}`)
    const second = await createRun(request, `Второй запуск ${stamp}`)
    await expect
      .poll(
        async () => {
          const response = await request.get("/api/v1/runs")
          const body = (await response.json()) as {
            runs: Array<{ run_id: string; status: string }>
          }
          const selected = body.runs.filter(
            (run) => run.run_id === first.run_id || run.run_id === second.run_id
          )
          return selected.length === 2
            ? selected.every((run) => run.status === "completed")
            : false
        },
        { timeout: 20_000 }
      )
      .toBe(true)

    let firstDetailCalls = 0
    await page.route(
      new RegExp(`/api/v1/runs/${first.run_id}$`),
      async (route) => {
        if (route.request().method() !== "GET") {
          await route.continue()
          return
        }
        firstDetailCalls += 1
        if (firstDetailCalls === 1) {
          await route.fulfill({
            status: 500,
            contentType: "application/json",
            body: JSON.stringify({
              error: { code: "temporary", message: "detail unavailable" },
            }),
          })
          return
        }
        // The slowed refresh belongs to the previous selection; the user has already moved on.
        await new Promise((resolve) => setTimeout(resolve, 4000))
        await route.continue()
      }
    )

    await open(page, "chat")
    await page.getByTestId(`session-${first.run_id}`).click()
    await expect(page.getByText(/Не удалось прочитать запуск/)).toBeVisible()
    await page.getByRole("button", { name: "Повторить" }).first().click()
    await page.getByTestId(`session-${second.run_id}`).click()

    await expect(page.locator("h1")).toContainText("Второй запуск")
    await page.waitForTimeout(4500)
    await expect(page.locator("h1")).toContainText("Второй запуск")
    await expect(page.getByTestId("run-status")).toContainText("готово")
  })

  test("a structured API error is shown as text, not as [object Object]", async ({
    page,
  }) => {
    await page.route("**/api/v1/runs", async (route) => {
      if (route.request().method() !== "POST") {
        await route.continue()
        return
      }
      await route.fulfill({
        status: 500,
        contentType: "application/json",
        body: JSON.stringify({
          error: {
            code: "provider_failed",
            message: "Провайдер локально недоступен",
          },
        }),
      })
    })

    await open(page, "chat")
    await page.getByTestId("composer-input").fill("Проверь текст ошибки")
    await page.getByTestId("composer-send").click()
    await expect(page.getByText("Провайдер локально недоступен")).toBeVisible()
    await expect(page.getByText("[object Object]")).toHaveCount(0)
  })

  test("a journal that stops accepting events becomes a failed run without reload", async ({
    page,
    request,
  }) => {
    const run = await createRun(
      request,
      `[slow] отказ журнала ${Date.now()}: прочитай AGENTS.md`
    )
    await open(page, "chat")
    await page.getByTestId(`session-${run.run_id}`).click()
    await expect(page.getByTestId("run-status")).toContainText("выполняется")

    const journal = path.join(
      e2eProjectRoot(),
      "runs",
      run.run_id,
      "events.jsonl"
    )
    await expect
      .poll(
        () =>
          fs.existsSync(journal) &&
          fs.readFileSync(journal, "utf8").includes('"type":"run.started"'),
        { timeout: 10_000 }
      )
      .toBe(true)

    // A directory at the journal path makes every later append fail on Unix and Windows alike,
    // without relying on read-only bits or root privileges.
    fs.renameSync(journal, `${journal}.detached`)
    fs.mkdirSync(journal)

    // The stream closes without a terminal frame. The UI must reconcile through GET detail and
    // show the real persisted diagnostic; it may not invent a terminal event or spin forever.
    await expect(page.getByTestId("run-status")).toContainText("ошибка", {
      timeout: 20_000,
    })
    await expect(
      page.getByTestId("message-feed").getByText(/Запуск завершился ошибкой/)
    ).toBeVisible()

    const detail = (await (
      await request.get(`/api/v1/runs/${run.run_id}`)
    ).json()) as { status: string; error?: string | null }
    expect(detail.status).toBe("failed")
    expect(detail.error ?? "").toContain("journal")

    // The same failure is what a reload sees; nothing depends on the live stream.
    await page.reload()
    await expect(page.getByTestId("top-bar")).toBeVisible()
    await page.getByTestId(`session-${run.run_id}`).click()
    await expect(page.getByTestId("run-status")).toContainText("ошибка")
    await expect(
      page.getByTestId("message-feed").getByText(/Запуск завершился ошибкой/)
    ).toBeVisible()
  })

  test("a denied tool fails closed and is visibly recorded", async ({
    page,
  }) => {
    await open(page, "chat")
    await page.getByTestId("composer-input").fill("[denied] запусти echo")
    await page.getByTestId("composer-send").click()

    await expect(page.getByTestId("run-status")).toContainText("готово", {
      timeout: 20_000,
    })
    const tool = page.getByTestId("tool-card").first()
    await expect(tool).toContainText("запрещено")
    await expect(tool).toContainText("bash")
    await tool.getByRole("button").first().click()
    await expect(tool).toContainText("ошибка")
    // A Deny rule is decided in the core: it never becomes an answerable question.
    await expect(page.getByTestId("permission-card")).toHaveCount(0)
    await expect(
      page.getByRole("button", { name: "Разрешить один раз" })
    ).toHaveCount(0)
  })

  test("stop cancels a running real run", async ({ page }) => {
    await open(page, "chat")
    await page.getByTestId("composer-input").fill("[slow] подожди и заверши")
    await page.getByTestId("composer-send").click()

    await expect(page.getByTestId("run-status")).toContainText("выполняется", {
      timeout: 10_000,
    })
    await page.getByTestId("composer-stop").click()
    await expect(page.getByTestId("run-status")).toContainText("отменено", {
      timeout: 20_000,
    })
    await expect(
      page.getByTestId("message-feed").getByText(/Запуск отменён/)
    ).toBeVisible()
  })

  test("diff review shows the real tracked edit of a real run", async ({
    page,
    request,
  }) => {
    fs.writeFileSync(
      path.join(e2eProjectRoot(), "known.txt"),
      "alpha\nbeta\ngamma\n"
    )
    const run = await createRun(request, "[diff] измени known.txt")
    await waitRun(request, run.run_id)

    await open(page, `diff/${run.run_id}`)
    await expect(page.getByTestId("diff-workspace")).toBeVisible()
    await expect(page.getByTestId("diff-file-tree")).toContainText("known.txt")
    await expect(page.getByTestId("diff-file-known.txt")).toContainText("M")
    await expect(page.getByTestId("diff-view")).toBeVisible()
    await expect(page.getByTestId("diff-view")).toContainText("BETA")
    await expect(page.getByTestId("diff-attribution")).toContainText(
      "точная привязка"
    )
    await expect(page.getByTestId("diff-coverage")).toContainText("write/edit")
    // The deep link survives a reload: the same artifact, not a fresh guess.
    await page.reload()
    await expect(page.getByTestId("diff-file-known.txt")).toBeVisible()
    await expect(page.getByTestId("diff-view")).toContainText("BETA")
  })

  test("a snapshot previews its files, cancels without a write, then restores once", async ({
    page,
    request,
  }) => {
    // The fixture is shared by the whole file; start from a known disk state so a previous
    // `[diff]` test cannot decide what this snapshot contains.
    const project = e2eProjectRoot()
    fs.writeFileSync(path.join(project, "known.txt"), "alpha\nbeta\ngamma\n")
    const run = await createRun(request, "[diff] измени known.txt для отката")
    await waitRun(request, run.run_id)
    expect(fs.readFileSync(path.join(project, "known.txt"), "utf8")).toContain(
      "BETA"
    )

    const list = (await (await request.get("/api/v1/undo")).json()) as {
      snapshots: { snapshot_id: string; run_id: string }[]
    }
    const snapshot = list.snapshots.find((item) => item.run_id === run.run_id)
    expect(snapshot).toBeDefined()

    // The run itself offers the entry point, and it names the verifiable snapshot.
    await open(page, "chat")
    await page.getByTestId(`session-${run.run_id}`).click()
    const openUndo = page.getByTestId("run-undo-open")
    await expect(openUndo).toBeVisible({ timeout: 10_000 })
    await openUndo.click()
    await expect(page.getByTestId("screen-undo")).toBeVisible()
    await expect(page).toHaveURL(new RegExp(`#/undo/${snapshot!.snapshot_id}`))
    await expect(page.getByTestId("undo-verified")).toBeVisible()
    await expect(page.getByTestId("undo-files")).toContainText("known.txt")
    await expect(page.getByTestId("undo-detail")).toContainText("Восстановить")

    // Cancel closes the confirmation and changes nothing on disk.
    await page.getByTestId("undo-restore").click()
    const dialog = page.getByTestId("undo-confirm")
    await expect(dialog).toBeVisible()
    await expect(dialog).toContainText("файлы будут восстановлены или удалены")
    await expect(page.getByTestId("undo-confirm-files")).toContainText(
      "known.txt"
    )
    await expect(page.getByTestId("undo-confirm-submit")).toBeDisabled()
    await page.getByTestId("undo-confirm-cancel").click()
    await expect(dialog).toHaveCount(0)
    expect(fs.readFileSync(path.join(project, "known.txt"), "utf8")).toContain(
      "BETA"
    )

    // A preview is not permission to overwrite bytes that appeared after it. The old
    // confirmation is refused, the new bytes survive, and the checkbox resets.
    fs.writeFileSync(path.join(project, "known.txt"), "alpha\nLATE CONTENT\n")
    await page.getByTestId("undo-restore").click()
    await page.getByTestId("undo-confirm-check").check()
    await page.getByTestId("undo-confirm-submit").click()
    await expect(page.getByTestId("undo-restore-error")).toContainText(
      "изменилось после предпросмотра"
    )
    await expect(page.getByTestId("undo-confirm-check")).not.toBeChecked()
    await expect(page.getByTestId("undo-confirm-submit")).toBeDisabled()
    await expect(page.getByTestId("undo-refresh-preview")).toBeVisible()
    expect(fs.readFileSync(path.join(project, "known.txt"), "utf8")).toBe(
      "alpha\nLATE CONTENT\n"
    )

    // The refresh is explicit; only the refreshed preview can be confirmed again.
    const refreshed = page.waitForResponse(
      (response) =>
        response.request().method() === "GET" &&
        new URL(response.url()).pathname ===
          `/api/v1/undo/${snapshot!.snapshot_id}`
    )
    await page.getByTestId("undo-refresh-preview").click()
    await refreshed
    await expect(page.getByTestId("undo-refresh-preview")).toHaveCount(0)
    await expect(page.getByTestId("undo-confirm-check")).not.toBeChecked()

    // An explicit confirmation is the only path that writes; the outcome is the API's counts.
    await page.getByTestId("undo-confirm-check").check()
    await page.getByTestId("undo-confirm-submit").click()
    await expect(page.getByTestId("undo-outcome")).toBeVisible({
      timeout: 20_000,
    })
    await expect(page.getByTestId("undo-outcome")).toContainText(
      "Восстановлено файлов: 1"
    )
    expect(fs.readFileSync(path.join(project, "known.txt"), "utf8")).toBe(
      "alpha\nbeta\ngamma\n"
    )

    // Reload reads the same record: the applied point no longer appears in the list.
    await page.reload()
    await expect(page.getByTestId("screen-undo")).toBeVisible()
    await expect(
      page.getByTestId(`undo-snapshot-${snapshot!.snapshot_id}`)
    ).toHaveCount(0)
    expect(fs.readFileSync(path.join(project, "known.txt"), "utf8")).toBe(
      "alpha\nbeta\ngamma\n"
    )
  })

  test("subagents lists the real nested run and says when there are none", async ({
    page,
    request,
  }) => {
    const run = await createRun(request, "[subagent] проверь known.txt")
    await waitRun(request, run.run_id)

    await open(page, `subagents/${run.run_id}`)
    await expect(page.getByTestId("subagents-workspace")).toBeVisible()
    await expect(page.getByTestId("subagent-list")).toContainText("reviewer")
    await expect(page.getByTestId("subagent-detail")).toContainText("отчёт")
    await expect(page.getByTestId("subagent-detail")).toContainText(
      "проверь known.txt и верни отчёт"
    )
    await expect(page.getByTestId("subagent-trace")).toContainText("read")
    await expect(page.getByTestId("subagent-report")).toContainText("Готово")

    const plain = await createRun(request, "прочитай AGENTS.md")
    await waitRun(request, plain.run_id)
    await open(page, `subagents/${plain.run_id}`)
    await expect(page.getByTestId("subagents-state-empty")).toBeVisible()
    await expect(page.getByTestId("subagent-list")).toContainText(
      "субагенты не запускались"
    )
    await expect(page.getByTestId("subagent-detail")).not.toContainText(
      "reviewer"
    )
  })
})

test.describe("persistent dialogues", () => {
  test("a dialogue keeps both turns after reload and shows one sidebar entity", async ({
    page,
    request,
  }) => {
    const marker = `d6-${Date.now()}`
    const sessionId = await createDialogue(request)
    const first = await createDialogueRun(
      request,
      sessionId,
      `[remember] ${marker}`
    )
    await waitRun(request, first.run_id)
    const second = await createDialogueRun(
      request,
      sessionId,
      `[recall] ${marker}`
    )
    await waitRun(request, second.run_id)

    const detail = await getDialogue(request, sessionId)
    expect(detail.turn_count).toBe(2)
    expect(detail.turns.map((turn) => turn.run_id)).toEqual([
      first.run_id,
      second.run_id,
    ])
    expect(second.session_id).toBe(sessionId)

    await open(page, `chat/${sessionId}`)
    const feed = page.getByTestId("message-feed")
    await expect(feed).toContainText(`[remember] ${marker}`)
    await expect(feed).toContainText(`Запомнил: ${marker}`)
    await expect(feed).toContainText(`[recall] ${marker}`)
    await expect(feed).toContainText(`Помню: ${marker}`)
    // The sidebar names the dialogue, not the two run ids behind it.
    await expect(page.getByTestId(`session-${sessionId}`)).toHaveCount(1)
    await expect(page.getByTestId(`session-${first.run_id}`)).toHaveCount(0)
    await expect(page.getByTestId(`session-${second.run_id}`)).toHaveCount(0)

    // A reload resolves the same dialogue id and restores the complete talk.
    await page.reload()
    await expect(page.getByTestId("top-bar")).toBeVisible()
    await expect(feed).toContainText(`Помню: ${marker}`)
    await expect(page.locator("h1")).toContainText(`[remember] ${marker}`)
    await expect(page.getByTestId(`session-${sessionId}`)).toHaveCount(1)
  })

  test("two dialogues never share their history and a new one starts empty", async ({
    page,
    request,
  }) => {
    const marker = `d6-${Date.now()}`
    const remembered = await createDialogue(request)
    const first = await createDialogueRun(
      request,
      remembered,
      `[remember] ${marker}`
    )
    await waitRun(request, first.run_id)

    const other = await createDialogue(request)
    const second = await createDialogueRun(request, other, `[recall] ${marker}`)
    await waitRun(request, second.run_id)

    await open(page, `chat/${other}`)
    const feed = page.getByTestId("message-feed")
    await expect(feed).toContainText(`Не помню: ${marker}`)
    await expect(feed).not.toContainText(`Запомнил: ${marker}`)

    // "Новый диалог" is a new context, not another view of the runs above.
    await page.getByTestId("new-session").click()
    await expect(page).toHaveURL(/#\/chat\/s-/)
    // The hash event is asynchronous: wait for the URL to leave the old dialogue before reading
    // the new id, otherwise the old hash still matches the generic pattern.
    await expect(page).not.toHaveURL(new RegExp(`#/chat/${other}$`))
    const createdId = new URL(page.url()).hash.split("/").pop()
    expect(createdId).toBeTruthy()
    expect(createdId).not.toBe(other)
    await expect(page.getByTestId("message-feed")).not.toContainText(
      `[remember] ${marker}`
    )
    await expect(page.getByTestId("message-feed")).not.toContainText(
      `[recall] ${marker}`
    )

    await page.getByTestId("composer-input").fill(`[recall] ${marker}`)
    await page.getByTestId("composer-send").click()
    await expect(page.getByTestId("message-feed")).toContainText(
      `Не помню: ${marker}`,
      { timeout: 20_000 }
    )
    const created = await getDialogue(request, createdId!)
    expect(created.turn_count).toBe(1)
    expect(created.legacy).toBe(false)
  })

  test("sending again continues the open dialogue with a separate run id", async ({
    page,
    request,
  }) => {
    const marker = `d6-${Date.now()}`
    const sessionId = await createDialogue(request)
    await open(page, `chat/${sessionId}`)
    await expect(page.getByTestId("composer-input")).toBeEnabled()

    await page.getByTestId("composer-input").fill(`[remember] ${marker}`)
    await page.getByTestId("composer-send").click()
    await expect(page.getByTestId("message-feed")).toContainText(
      `Запомнил: ${marker}`,
      { timeout: 20_000 }
    )

    await page.getByTestId("composer-input").fill(`[recall] ${marker}`)
    await page.getByTestId("composer-send").click()
    await expect(page.getByTestId("message-feed")).toContainText(
      `Помню: ${marker}`,
      { timeout: 20_000 }
    )
    await expect(page).toHaveURL(new RegExp(`#/chat/${sessionId}$`))
    await expect(page.getByTestId(`session-${sessionId}`)).toHaveCount(1)

    const detail = await getDialogue(request, sessionId)
    expect(detail.turn_count).toBe(2)
    expect(new Set(detail.turns.map((turn) => turn.run_id)).size).toBe(2)
    expect(detail.turns.every((turn) => turn.session_id === sessionId)).toBe(
      true
    )
  })

  test("a legacy standalone run is readable but sending starts a new dialogue", async ({
    page,
    request,
  }) => {
    const marker = `d6-${Date.now()}`
    const legacy = await createRun(request, `[remember] ${marker}`)
    await waitRun(request, legacy.run_id)

    await open(page, `chat/${legacy.run_id}`)
    const feed = page.getByTestId("message-feed")
    await expect(feed).toContainText(`Запомнил: ${marker}`)
    await expect(page.getByTestId(`session-${legacy.run_id}`)).toContainText(
      "один запуск"
    )

    // Its request never named a dialogue, so it cannot be continued in place.
    await page.getByTestId("composer-input").fill(`[recall] ${marker}`)
    await page.getByTestId("composer-send").click()
    await expect(page.getByTestId("message-feed")).toContainText(
      `Не помню: ${marker}`,
      { timeout: 20_000 }
    )
    await expect(page).toHaveURL(/#\/chat\/s-/)
    const createdId = new URL(page.url()).hash.split("/").pop()!
    const created = await getDialogue(request, createdId)
    expect(created.turn_count).toBe(1)
    expect(created.legacy).toBe(false)
    // The old run remains its own readable one-turn entity.
    const stillLegacy = await getDialogue(request, legacy.run_id)
    expect(stillLegacy.legacy).toBe(true)
  })

  test("cancelling a dialogue turn keeps the dialogue without a partial turn", async ({
    page,
    request,
  }) => {
    const sessionId = await createDialogue(request)
    await open(page, `chat/${sessionId}`)
    await page
      .getByTestId("composer-input")
      .fill(`[slow] отмена в диалоге ${Date.now()}`)
    await page.getByTestId("composer-send").click()
    await expect(page.getByTestId("run-status")).toContainText("выполняется", {
      timeout: 20_000,
    })
    await page.getByTestId("composer-stop").click()
    await expect(page.getByTestId("run-status")).toContainText("отменено", {
      timeout: 20_000,
    })
    await expect(page.getByTestId("message-feed")).toContainText(
      "Запуск отменён"
    )
    const detail = await getDialogue(request, sessionId)
    expect(detail.turn_count).toBe(0)
    expect(detail.turns).toEqual([])
    await expect(page.getByTestId(`session-${sessionId}`)).toHaveCount(1)
  })
})

test.describe("demo mode", () => {
  test("explicit demo shows the static fixtures and a clear banner", async ({
    page,
  }) => {
    await open(page, "chat", { demo: true })
    await expect(page.getByTestId("demo-banner")).toBeVisible()
    await expect(page.getByTestId("backend-badge")).toContainText("демо")
    await expect(page.getByTestId("permission-card")).toBeVisible()
    await expect(page.getByTestId("session-session-timeouts")).toHaveAttribute(
      "title",
      /Таймауты провайдера и один повтор/
    )

    await page.getByTestId("composer-input").fill("Проверь таймауты")
    await page.getByTestId("composer-send").click()
    await expect(page.getByText("Демо-действие").last()).toBeVisible()
    await expect(page.getByTestId("composer-input")).toHaveValue(
      "Проверь таймауты"
    )
  })

  test("when the API is unreachable the UI falls back to labelled demo", async ({
    page,
  }) => {
    await page.route("**/api/v1/**", (route) => route.abort())
    await open(page, "chat")
    await expect(page.getByTestId("demo-banner")).toBeVisible()
    await expect(page.getByTestId("permission-card")).toBeVisible()
    await expect(page.getByTestId("tool-card").first()).toBeVisible()
  })

  test("demo diff review and subagents still render their fixtures", async ({
    page,
  }) => {
    await open(page, "diff", { demo: true })
    await expect(page.getByTestId("diff-workspace")).toBeVisible()
    await expect(page.getByTestId("diff-view")).toBeVisible()

    await open(page, "subagents", { demo: true })
    await expect(page.getByTestId("subagents-workspace")).toBeVisible()
    await expect(page.getByTestId("subagent-activity")).toBeVisible()
  })
})

test.describe("appearance", () => {
  test("theme toggle switches to light and back", async ({ page }) => {
    await open(page, "chat")
    await expect(page.locator("html")).toHaveClass(/dark/)

    await page.getByTestId("theme-toggle").click()
    await expect(page.locator("html")).not.toHaveClass(/dark/)

    await page.getByTestId("theme-toggle").click()
    await expect(page.locator("html")).toHaveClass(/dark/)
  })

  test("font size control scales text, not only the root", async ({ page }) => {
    await open(page, "chat")
    const input = page.getByTestId("composer-input")
    const before = await input.evaluate((element) =>
      Number.parseFloat(getComputedStyle(element).fontSize)
    )

    await page.getByTestId("appearance-trigger").click()
    await page.getByTestId("font-size-lg").click()
    await expect(page.locator("html")).toHaveAttribute("data-font-size", "lg")

    const rootSize = await page.evaluate(() =>
      Number.parseFloat(getComputedStyle(document.documentElement).fontSize)
    )
    const after = await input.evaluate((element) =>
      Number.parseFloat(getComputedStyle(element).fontSize)
    )
    expect(rootSize).toBeGreaterThan(16)
    expect(after).toBeGreaterThan(before + 0.5)
    expect(
      await page.evaluate(() => localStorage.getItem("harness-appearance"))
    ).toContain("lg")
  })

  test("theme choice survives a reload", async ({ page }) => {
    await open(page, "chat")
    await page.getByTestId("theme-toggle").click()
    await page.reload()
    await expect(page.locator("html")).not.toHaveClass(/dark/)
    await page.evaluate(() => localStorage.clear())
  })

  test("theme and appearance still work when storage is blocked", async ({
    browser,
  }) => {
    const context = await browser.newContext()
    await context.addInitScript(() => {
      Object.defineProperty(window, "localStorage", {
        configurable: true,
        get() {
          throw new DOMException("Storage is blocked", "SecurityError")
        },
      })
    })
    const page = await context.newPage()
    const errors = collectErrors(page)

    await open(page, "chat")
    await expect(page.locator("html")).toHaveClass(/dark/)
    await page.getByTestId("theme-toggle").click()
    await expect(page.locator("html")).not.toHaveClass(/dark/)
    await page.getByTestId("appearance-trigger").click()
    await page.getByTestId("font-size-lg").click()
    await expect(page.locator("html")).toHaveAttribute("data-font-size", "lg")
    expect(errors).toEqual([])

    await context.close()
  })
})

test.describe("responsive layout (1280 / 1440 / 1920)", () => {
  for (const viewport of [
    { width: 1280, height: 800 },
    { width: 1440, height: 900 },
    { width: 1920, height: 1080 },
  ]) {
    test(`${viewport.width}x${viewport.height}: no horizontal overflow, composer available`, async ({
      page,
    }) => {
      await page.setViewportSize(viewport)
      await open(page, "chat")

      const overflow = await page.evaluate(
        () =>
          document.documentElement.scrollWidth -
          document.documentElement.clientWidth
      )
      expect(overflow).toBeLessThanOrEqual(1)
      await expect(page.getByTestId("composer-input")).toBeInViewport()

      const box = await page.getByTestId("session-list").boundingBox()
      expect(box).not.toBeNull()
      expect(Math.round(box!.width)).toBe(240)

      // The right panel is an overlay below 1440 and a static column above it.
      if (viewport.width >= 1440) {
        await expect(page.getByTestId("chat-details")).toBeVisible()
      } else {
        await expect(page.getByTestId("chat-details")).toHaveCount(0)
      }
    })
  }
})

/** Each scenario owns the disposable proof file, so serial tests cannot see a previous one. */
function proofPath(): string {
  return path.join(e2eProjectRoot(), "permission-proof.txt")
}

async function askForPermission(
  page: Page,
  message: string
): Promise<ReturnType<Page["getByTestId"]>> {
  fs.rmSync(proofPath(), { force: true })
  // Every scenario owns a fresh dialogue: a sequential test must not inherit an earlier pending or
  // completed turn, and the server's one-active-turn guard must not see the previous scenario.
  const created = await page.request.post("/api/v1/sessions", {
    headers: {
      "Content-Type": "application/json",
      "X-Harness-CSRF": "1",
    },
    data: {},
  })
  expect(created.status()).toBe(201)
  const session = (await created.json()) as { session_id: string }
  await open(page, `chat/${session.session_id}`)
  await page.getByTestId("composer-input").fill(message)
  await page.getByTestId("composer-send").click()
  const card = page.getByTestId("permission-card").last()
  await expect(card).toBeVisible({ timeout: 20_000 })
  await expect(card).toHaveAttribute("data-permission-state", "pending")
  return card
}

test.describe("interactive permission round-trip", () => {
  test("an Ask tool waits for one approval and executes exactly once", async ({
    page,
  }) => {
    await open(page, "chat")
    const card = await askForPermission(page, "[ask] запиши доказательство")
    await expect(page.getByTestId("run-status")).toContainText(
      "ждёт подтверждения"
    )
    await expect(card).toContainText("printf approved >> permission-proof.txt")
    await expect(card).toContainText("bash")
    await expect(card.getByTestId("permission-allow")).toHaveText(
      "Разрешить один раз"
    )
    await expect(card.getByTestId("permission-deny")).toHaveText("Отклонить")
    // No persistent grant and no demo action on a live card.
    await expect(page.getByRole("button", { name: "Всегда" })).toHaveCount(0)
    expect(fs.existsSync(proofPath())).toBe(false)

    await card.getByTestId("permission-allow").click()
    await expect(card).toHaveAttribute("data-permission-state", "allow_once")
    await expect(card.getByTestId("permission-note")).toContainText(
      "Разрешено один раз"
    )
    await expect(page.getByTestId("run-status")).toContainText("готово", {
      timeout: 20_000,
    })
    await expect(page.getByTestId("tool-card").last()).toContainText(
      "выполнено по разовому разрешению"
    )
    expect(fs.readFileSync(proofPath(), "utf8")).toBe("approved")

    // Reload shows the same decision and cannot replay it; the output file stays single.
    await page.reload()
    await expect(page.getByTestId("top-bar")).toBeVisible()
    await expect(card).toHaveAttribute("data-permission-state", "allow_once")
    await expect(card.getByTestId("permission-allow")).toHaveCount(0)
    expect(fs.readFileSync(proofPath(), "utf8")).toBe("approved")
  })

  test("a truncated command blocks approval until the full call is revealed", async ({
    page,
  }) => {
    const card = await askForPermission(page, "[ask-long] покажи полный вызов")
    // The cut preview is not shown as if it were the command, and no approval is offered yet.
    await expect(card.getByTestId("permission-truncated-warning")).toBeVisible()
    // The cut preview is replaced by the warning, not shown as if it were the call.
    await expect(card.getByTestId("permission-preview")).toHaveCount(0)
    await expect(card.getByTestId("permission-allow")).toBeDisabled()
    expect(fs.existsSync(proofPath())).toBe(false)

    await card.getByTestId("permission-reveal").click()
    const dialog = page.getByTestId("permission-dialog")
    await expect(dialog).toBeVisible()
    const fullCall = dialog.getByTestId("permission-full-call")
    await expect(fullCall).toContainText("true #")
    await expect(fullCall).toContainText(
      "printf approved >> permission-proof.txt"
    )
    // The raw JSON is the exact argument object the decision is bound to.
    await expect(dialog.getByTestId("permission-raw-arguments")).toContainText(
      "printf approved >> permission-proof.txt"
    )

    await dialog.getByTestId("permission-allow-from-dialog").click()
    await expect(dialog).toHaveCount(0)
    await expect(card).toHaveAttribute("data-permission-state", "allow_once")
    await expect(card.getByTestId("permission-note")).toContainText(
      "Разрешено один раз"
    )
    await expect(page.getByTestId("run-status")).toContainText("готово", {
      timeout: 20_000,
    })
    // The exact full command ran once, including its invisible tail.
    expect(fs.readFileSync(proofPath(), "utf8")).toBe("approved")

    await page.reload()
    await expect(page.getByTestId("top-bar")).toBeVisible()
    await expect(card).toHaveAttribute("data-permission-state", "allow_once")
    await expect(card.getByTestId("permission-allow")).toHaveCount(0)
    expect(fs.readFileSync(proofPath(), "utf8")).toBe("approved")
  })

  test("denying a pending Ask executes nothing", async ({ page }) => {
    const card = await askForPermission(page, "[ask] не выполняй это")
    await card.getByTestId("permission-deny").click()
    await expect(card).toHaveAttribute("data-permission-state", "deny")
    await expect(card.getByTestId("permission-note")).toContainText("Отклонено")
    await expect(page.getByTestId("run-status")).toContainText("готово", {
      timeout: 20_000,
    })
    await expect(page.getByTestId("tool-card").last()).toContainText(
      "не выполнено"
    )
    expect(fs.existsSync(proofPath())).toBe(false)

    await page.reload()
    await expect(page.getByTestId("top-bar")).toBeVisible()
    await expect(card).toHaveAttribute("data-permission-state", "deny")
    await expect(card.getByTestId("permission-deny")).toHaveCount(0)
    expect(fs.existsSync(proofPath())).toBe(false)
  })

  test("a pending Ask survives a reload within the deadline", async ({
    page,
  }) => {
    const card = await askForPermission(
      page,
      "[ask] подожди после перезагрузки"
    )
    await page.reload()
    await expect(page.getByTestId("top-bar")).toBeVisible()
    await expect(card).toBeVisible()
    await expect(card).toHaveAttribute("data-permission-state", "pending")
    await expect(card.getByTestId("permission-allow")).toBeVisible()
    expect(fs.existsSync(proofPath())).toBe(false)
    // The recovered card still binds the only decision to this call.
    await card.getByTestId("permission-deny").click()
    await expect(card).toHaveAttribute("data-permission-state", "deny")
    expect(fs.existsSync(proofPath())).toBe(false)
  })

  test("cancelling a run while the question is pending denies it", async ({
    page,
  }) => {
    const card = await askForPermission(page, "[ask] отмени вопрос")
    await page.getByTestId("composer-stop").click()
    await expect(card).toHaveAttribute("data-permission-state", "cancelled", {
      timeout: 20_000,
    })
    await expect(card.getByTestId("permission-note")).toContainText(
      "Запуск отменён"
    )
    await expect(page.getByTestId("run-status")).toContainText("отменено")
    expect(fs.existsSync(proofPath())).toBe(false)
  })

  test("an unanswered Ask expires to a denial", async ({ page }) => {
    const card = await askForPermission(page, "[ask] не отвечай")
    await expect(card).toHaveAttribute("data-permission-state", "timeout", {
      timeout: 25_000,
    })
    await expect(card.getByTestId("permission-note")).toContainText(
      "Время ожидания истекло"
    )
    await expect(page.getByTestId("tool-card").last()).toContainText(
      "не выполнено"
    )
    expect(fs.existsSync(proofPath())).toBe(false)
  })

  test("a failed resolve shows an API error without losing the question", async ({
    page,
  }) => {
    const card = await askForPermission(page, "[ask] проверь ошибку API")
    await page.route("**/permissions/*/resolve", (route) => route.abort())
    await card.getByTestId("permission-allow").click()
    await expect(page.getByTestId("permission-error")).toContainText(
      "Не удалось применить решение"
    )
    // The server never saw the decision, so the card is still actionable after reconciliation.
    await expect(card).toHaveAttribute("data-permission-state", "pending")
    expect(fs.existsSync(proofPath())).toBe(false)
    await page.unroute("**/permissions/*/resolve")
    await card.getByTestId("permission-deny").click()
    await expect(card).toHaveAttribute("data-permission-state", "deny")
    expect(fs.existsSync(proofPath())).toBe(false)
  })

  test("a lost journal stream is shown while the pending question stays valid", async ({
    page,
  }) => {
    const card = await askForPermission(page, "[ask] потеряй поток")
    await page.route("**/runs/*/events*", (route) => route.abort())
    await page.reload()
    await expect(page.getByTestId("stream-lost")).toBeVisible({
      timeout: 20_000,
    })
    await expect(card).toHaveAttribute("data-permission-state", "pending")
    await expect(card.getByTestId("permission-allow")).toBeVisible()
    await page.unroute("**/runs/*/events*")
    await card.getByTestId("permission-deny").click()
    await expect(card).toHaveAttribute("data-permission-state", "deny")
    expect(fs.existsSync(proofPath())).toBe(false)
  })
})

test.describe("Laboratory UX R04", () => {
  function experiment(verified: boolean) {
    return {
      run_id: "ui-lab-exp",
      plan_id: "ui-plan",
      title: "UI experiment",
      task: "ui task",
      created_at: "2026-11-12T02:43:10Z",
      status: "verified",
      verdict: { gate: "PASS" },
      baseline_id: "baseline-1",
      candidate_id: "candidate-1",
      parent_candidate_id: null,
      suite: null,
      producer: { mode: "offline", requests: 0 },
      budget: {
        limits: {
          time_secs: 1,
          files: 1,
          requests: 1,
          disk_bytes: 1,
          spend_cents: 1,
        },
        used: {
          time_secs: 0,
          files: 0,
          requests: 0,
          disk_bytes: 0,
          spend_cents: 0,
        },
      },
      taint: [],
      evidence: 1,
      notes: "",
      verified,
      problems: [],
      source: "test",
      plan: null,
      manifest: null,
    }
  }

  test("mobile tabs expose overflow and keep every tab and deep link reachable", async ({
    page,
  }) => {
    const errors = collectErrors(page)
    await page.setViewportSize({ width: 390, height: 844 })
    await open(page, "laboratory")
    await expect(page.getByTestId("screen-laboratory")).toBeVisible()

    const metrics = await page
      .getByTestId("lab-tab-scroll")
      .evaluate((el) => ({ scrollWidth: el.scrollWidth, clientWidth: el.clientWidth }))
    expect(metrics.scrollWidth).toBeGreaterThan(metrics.clientWidth)
    await expect(page.getByTestId("lab-tab-overflow-right")).toBeVisible()
    await expect(page.getByTestId("lab-tab-overflow-hint")).toHaveText(/прокрут/i)

    const scroll = page.getByTestId("lab-tab-scroll")
    await scroll.focus()
    await page.keyboard.press("ArrowRight")
    await expect
      .poll(() => scroll.evaluate((el) => el.scrollLeft))
      .toBeGreaterThan(0)

    for (const tab of [
      "overview",
      "experiments",
      "candidates",
      "quarantine",
      "pilot",
      "review",
    ]) {
      await page.getByTestId(`lab-tab-${tab}`).click()
      await expect(page.getByTestId(`lab-tab-${tab}`)).toHaveAttribute(
        "aria-selected",
        "true"
      )
      await expect
        .poll(() => tabFullyVisible(page, tab), { timeout: 2_000 })
        .toBe(true)
    }
    await expect(page.getByTestId("lab-tab-overflow-left")).toBeVisible()

    await open(page, "laboratory/review")
    await expect(page.getByTestId("lab-review")).toBeVisible()
    await expect
      .poll(() => tabFullyVisible(page, "review"), { timeout: 2_000 })
      .toBe(true)

    await page.emulateMedia({ reducedMotion: "reduce" })
    await open(page, "laboratory/pilot")
    await expect(page.getByTestId("lab-pilot-empty")).toBeVisible()
    await expect
      .poll(() => tabFullyVisible(page, "pilot"), { timeout: 2_000 })
      .toBe(true)
    expect(errors).toEqual([])
  })

  test("desktop tabs fit without a fake overflow affordance", async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, "laboratory")
    const metrics = await page
      .getByTestId("lab-tab-scroll")
      .evaluate((el) => ({ scrollWidth: el.scrollWidth, clientWidth: el.clientWidth }))
    expect(metrics.scrollWidth).toBeLessThanOrEqual(metrics.clientWidth + 1)
    await expect(page.getByTestId("lab-tab-overflow-right")).toHaveCount(0)
    await expect(page.getByTestId("lab-tab-overflow-left")).toHaveCount(0)
    await expect(page.getByTestId("lab-tab-overflow-hint")).toHaveCount(0)
    for (const tab of [
      "overview",
      "experiments",
      "candidates",
      "quarantine",
      "pilot",
      "review",
    ]) {
      await expect(page.getByTestId(`lab-tab-${tab}`)).toBeVisible()
    }
    expect(errors).toEqual([])
  })

  test("experiment header shows verification once and never hides a warning", async ({
    page,
  }) => {
    const errors = collectErrors(page)
    let current = experiment(true)
    await page.route("**/api/v1/laboratory/experiments", (route) =>
      route.fulfill({
        json: {
          experiments: [current],
          warnings: [],
          source: "test",
          limit: 20,
          total: 1,
          truncated: false,
          measured: 1,
        },
      })
    )
    await page.route("**/api/v1/laboratory/experiments/ui-lab-exp", (route) =>
      route.fulfill({ json: { experiment: current } })
    )
    await open(page, "laboratory/experiments/ui-lab-exp")
    await expect(page.getByTestId("lab-experiment-detail")).toBeVisible()
    const header = page
      .locator('[data-testid="lab-experiment-detail"] > div')
      .first()
    await expect(header.getByText("verified", { exact: true })).toHaveCount(1)
    await expect(header.getByText("не verified", { exact: true })).toHaveCount(0)

    current = experiment(false)
    await page.reload()
    await expect(header.getByText("не verified", { exact: true })).toHaveCount(1)
    await expect(header.getByText("verified", { exact: true })).toHaveCount(1)
    expect(errors).toEqual([])
  })

  test("pilot limitations are a run-time snapshot and next-task is shown separately", async ({
    page,
  }) => {
    const errors = collectErrors(page)
    const stale =
      "next-task has not run yet: TRANSFER=NOT_MEASURED and the primary verdict is INCONCLUSIVE"
    const report = {
      schema_version: 1,
      kind: "harness2.pilot-report",
      run_id: "ui-pilot-run",
      pilot_id: "ui-pilot",
      title: "UI pilot",
      mode: "offline",
      status: "completed",
      real_pilot: "NOT_RUN_OWNER_BUDGET",
      plan_sha256: "a".repeat(64),
      base_tree: "d25bfbb7dd5d20c9",
      candidate_tree: "ca8261dc50f006e5",
      origin: "RED_TO_GREEN",
      held_out: "RED_TO_GREEN",
      next: "RED_TO_GREEN",
      primary: "IMPROVEMENT_DEMONSTRATED",
      transfer: "TRANSFER_DEMONSTRATED",
      improvement_demonstrated: true,
      gate_passed: true,
      gate: {
        verdict: "PASS",
        note: "no regression",
        regressions: [],
        failed_checks: [],
      },
      metrics: null,
      checks: [],
      phases: [],
      usage: {
        requests: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        tokens: 0,
        cost_usd: 0,
        cost_reported: false,
      },
      owner: null,
      artifacts: 12,
      provenance_complete: true,
      taint: ["unverified", "provisional"],
      trust: "provisional",
      quarantine: { state: "not_saved", reason: "not part of R01" },
      limitations: ["offline/stub run", stale],
      next_task: {
        task: "next",
        mode: "offline",
        created_at: "2026-11-16T03:19:47Z",
        checks: [],
        verdict: {
          primary: "IMPROVEMENT_DEMONSTRATED",
          origin: "RED_TO_GREEN",
          held_out: "RED_TO_GREEN",
          next: "RED_TO_GREEN",
          transfer: "TRANSFER_DEMONSTRATED",
          improvement_demonstrated: true,
          gate_passed: true,
          confidence: "low",
          notes: [],
        },
        usage: {
          requests: 0,
          prompt_tokens: 0,
          completion_tokens: 0,
          tokens: 0,
          cost_usd: 0,
          cost_reported: false,
        },
        limitations: ["one next-task measurement per pilot run"],
      },
    }
    await page.route("**/api/v1/pilot/runs", (route) =>
      route.fulfill({
        json: { runs: [{ run_id: "ui-pilot-run", status: "completed", verified: true }] },
      })
    )
    await page.route("**/api/v1/pilot/runs/ui-pilot-run", (route) =>
      route.fulfill({
        json: {
          report,
          verify: { ok: true, run_id: "ui-pilot-run", checked_artifacts: 12, problems: [] },
        },
      })
    )
    await open(page, "pilot/ui-pilot-run")
    await expect(page.getByTestId("lab-pilot-detail")).toContainText("NOT_SUPPORTED")
    await expect(page.getByTestId("lab-pilot-next-task")).toContainText(
      "TRANSFER_DEMONSTRATED"
    )
    await expect(page.getByTestId("lab-pilot-next-task")).toContainText("создано")
    await expect(
      page.getByText("Ограничения (run-time snapshot)")
    ).toBeVisible()
    await expect(page.getByTestId("lab-pilot-snapshot-note")).toContainText(
      "не переписывается"
    )
    await expect(page.getByTestId("lab-pilot-detail")).toContainText(stale)
    await expect(page.getByRole("button", { name: /применить|apply|promote/i })).toHaveCount(0)
    expect(errors).toEqual([])
  })
})

test.describe("M9-D pilot evidence", () => {
  const report = {
    schema_version: 1,
    kind: "harness2.pilot",
    run_id: "ui-pilot-run",
    pilot_id: "ui-pilot",
    title: "UI pilot",
    mode: "offline",
    status: "awaiting_next_task",
    real_pilot: "NOT_RUN_OWNER_BUDGET",
    plan_sha256: "a".repeat(64),
    base_tree: "d25bfbb7dd5d20c9",
    candidate_tree: "ca8261dc50f006e5",
    origin: "RED_TO_GREEN",
    held_out: "RED_TO_GREEN",
    next: "NOT_MEASURED",
    primary: "INCONCLUSIVE",
    transfer: "NOT_MEASURED",
    improvement_demonstrated: true,
    gate_passed: true,
    gate: { verdict: "PASS", note: "no regression", regressions: [], failed_checks: [] },
    metrics: {
      baseline_origin_passed: false,
      candidate_origin_passed: true,
      baseline_held_out_passed: false,
      candidate_held_out_passed: true,
      baseline_next_passed: null,
      candidate_next_passed: null,
      improvement_demonstrated: true,
      transfer_demonstrated: null,
      regressions: [],
      overfit_gap: 0,
      false_improvement: [],
      provenance_complete: true,
      cases: 1,
      confidence: "low",
    },
    checks: [],
    phases: [],
    usage: {
      requests: 0,
      prompt_tokens: 0,
      completion_tokens: 0,
      tokens: 0,
      cost_usd: 0,
      cost_reported: false,
    },
    owner: null,
    artifacts: 12,
    provenance_complete: true,
    taint: ["unverified", "provisional"],
    trust: "provisional",
    quarantine: { state: "not_saved", reason: "not part of R01" },
    limitations: ["offline/stub run"],
    next_task: null,
  }

  test("pilot page is read-only and states missing transfer evidence", async ({
    page,
  }) => {
    const errors = collectErrors(page)
    await page.route("**/api/v1/pilot/runs", (route) =>
      route.fulfill({
        json: {
          runs: [{ run_id: "ui-pilot-run", status: "awaiting_next_task", verified: true }],
        },
      })
    )
    await page.route("**/api/v1/pilot/runs/ui-pilot-run", (route) =>
      route.fulfill({
        json: {
          report,
          verify: { ok: true, run_id: "ui-pilot-run", checked_artifacts: 12, problems: [] },
        },
      })
    )
    await open(page, "pilot/ui-pilot-run")
    await expect(page.getByTestId("laboratory-workspace")).toBeVisible()
    await expect(page.getByTestId("lab-pilot-detail")).toBeVisible()
    await expect(page.getByTestId("lab-pilot-detail")).toContainText("NOT_MEASURED")
    await expect(page.getByTestId("lab-pilot-detail")).toContainText("Pilot evidence, не запуск")
    await expect(page.getByRole("button", { name: /применить|apply|promote/i })).toHaveCount(0)
    expect(errors).toEqual([])
  })
})
