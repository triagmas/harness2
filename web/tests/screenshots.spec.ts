import { mkdirSync } from "node:fs"
import path from "node:path"

import { expect, test, type APIRequestContext, type Page } from "@playwright/test"

/**
 * Captures D2 evidence. This is a deliberate, separate command (`npm run screenshots`) and never
 * runs as part of `test:ui`, so reference PNGs are not silently rewritten.
 *
 * The "real" shots use the same-origin Rust API and its deterministic local stub. The "demo"
 * shots use the D1 fixtures through the explicit demo switch, which keeps the layout comparison
 * against the base revision honest.
 */
const VIEWPORTS = [
  { width: 1280, height: 800 },
  { width: 1440, height: 900 },
  { width: 1920, height: 1080 },
] as const

const OUT_DIR = path.resolve(process.cwd(), "../docs/webui-d2/screenshots")
const MESSAGE = "Покажи, что читаешь AGENTS.md, и заверши"

test.use({ reducedMotion: "reduce" })

async function open(page: Page, route: string, demo = false) {
  await page.goto(`${demo ? "/?demo=1" : "/"}#/${route}`)
  await expect(page.getByTestId("top-bar")).toBeVisible()
  await page.evaluate(() => document.fonts.ready)
  await page.waitForTimeout(150)
}

async function newCompletedRun(request: APIRequestContext): Promise<string> {
  const response = await request.post("/api/v1/runs", {
    headers: {
      "Content-Type": "application/json",
      "Idempotency-Key": `shots-${Date.now()}-${Math.random().toString(36).slice(2)}`,
      "X-Harness-CSRF": "1",
    },
    data: { message: MESSAGE },
  })
  expect(response.status()).toBe(202)
  const { run_id } = (await response.json()) as { run_id: string }

  for (let attempt = 0; attempt < 200; attempt += 1) {
    const detail = await request.get(`/api/v1/runs/${run_id}`)
    const body = (await detail.json()) as { status: string }
    if (body.status === "completed") {
      return run_id
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
  throw new Error("run did not complete")
}

async function openRun(page: Page, runId: string) {
  await open(page, "chat")
  await page.getByTestId(`session-${runId}`).click()
  await expect(page.getByTestId("run-status")).toContainText("готово")
  await expect(page.getByTestId("tool-card").first()).toBeVisible()
}

test.beforeAll(() => {
  mkdirSync(OUT_DIR, { recursive: true })
})

test.describe("real API evidence", () => {
  let runId = ""

  test.beforeAll(async ({ request }) => {
    runId = await newCompletedRun(request)
  })

  for (const viewport of VIEWPORTS) {
    test(`chat ${viewport.width}x${viewport.height}`, async ({ page }) => {
      await page.setViewportSize(viewport)
      await openRun(page, runId)
      await page.waitForTimeout(150)
      await page.screenshot({
        path: path.join(OUT_DIR, `chat-${viewport.width}x${viewport.height}.png`),
        animations: "disabled",
      })
    })
  }

  test("chat light 1440x900", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 })
    await openRun(page, runId)
    await page.getByTestId("theme-toggle").click()
    await expect(page.locator("html")).not.toHaveClass(/dark/)
    await page.waitForTimeout(150)
    await page.screenshot({
      path: path.join(OUT_DIR, "chat-light-1440x900.png"),
      animations: "disabled",
    })
  })

  test("chat panel 1280x800", async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 800 })
    await openRun(page, runId)
    await page.getByTestId("toggle-right-panel").click()
    await expect(page.getByTestId("chat-details")).toBeVisible()
    await page.screenshot({
      path: path.join(OUT_DIR, "chat-panel-1280x800.png"),
      animations: "disabled",
    })
  })

  test("diff is unavailable 1440x900", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 })
    await open(page, "diff")
    await expect(page.getByTestId("unavailable-diff")).toBeVisible()
    await page.screenshot({
      path: path.join(OUT_DIR, "diff-not-available-1440x900.png"),
      animations: "disabled",
    })
  })

  test("subagents are unavailable 1440x900", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 })
    await open(page, "subagents")
    await expect(page.getByTestId("unavailable-subagents")).toBeVisible()
    await page.screenshot({
      path: path.join(OUT_DIR, "subagents-not-available-1440x900.png"),
      animations: "disabled",
    })
  })
})

test.describe("demo parity (same fixtures as D1)", () => {
  test("chat demo 1440x900", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 })
    await open(page, "chat", true)
    await page.waitForTimeout(150)
    await page.screenshot({
      path: path.join(OUT_DIR, "chat-demo-1440x900.png"),
      animations: "disabled",
    })
  })

  test("diff demo 1440x900", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 })
    await open(page, "diff", true)
    await expect(page.getByTestId("diff-view")).toBeVisible()
    await page.screenshot({
      path: path.join(OUT_DIR, "diff-demo-1440x900.png"),
      animations: "disabled",
    })
  })

  test("subagents demo 1440x900", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 })
    await open(page, "subagents", true)
    await expect(page.getByTestId("subagent-activity")).toBeVisible()
    await page.screenshot({
      path: path.join(OUT_DIR, "subagents-demo-1440x900.png"),
      animations: "disabled",
    })
  })
})
