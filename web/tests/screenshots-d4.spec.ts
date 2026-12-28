import { mkdirSync } from "node:fs"
import path from "node:path"

import { expect, test, type APIRequestContext, type Page } from "@playwright/test"

/**
 * D4 evidence: the real Diff Review and Subagents screens, built from `harness serve` artifacts
 * of two real runs (the local deterministic stub drives the model). Captured by
 * `npm run screenshots:d4`; never part of `test:ui`, so tracked PNGs only change on request.
 *
 * The before set in `screenshots/before/` is the D2 gate captured at the same viewports, themes
 * and scenario names; `after/` repeats those names so the PR comparison is literal.
 */
const VIEWPORTS = [
  { width: 1280, height: 800 },
  { width: 1440, height: 900 },
  { width: 1920, height: 1080 },
] as const

const OUT_DIR = path.resolve(process.cwd(), "../docs/webui-d4/screenshots/after")

test.use({ reducedMotion: "reduce" })

async function completeRun(
  request: APIRequestContext,
  message: string
): Promise<string> {
  const response = await request.post("/api/v1/runs", {
    headers: {
      "Content-Type": "application/json",
      "Idempotency-Key": `d4-shots-${Date.now()}-${Math.random().toString(36).slice(2)}`,
      "X-Harness-CSRF": "1",
    },
    data: { message },
  })
  expect(response.status()).toBe(202)
  const { run_id } = (await response.json()) as { run_id: string }
  for (let attempt = 0; attempt < 400; attempt += 1) {
    const body = (await (await request.get(`/api/v1/runs/${run_id}`)).json()) as {
      status: string
    }
    if (body.status === "completed") {
      return run_id
    }
    if (body.status !== "running") {
      throw new Error(`run ${run_id} ended as ${body.status}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 50))
  }
  throw new Error(`run ${run_id} never completed`)
}

async function openRun(page: Page, route: string) {
  await page.goto(`/#/${route}`)
  await expect(page.getByTestId("top-bar")).toBeVisible()
  await page.evaluate(() => document.fonts.ready)
  await page.waitForTimeout(250)
}

async function capture(
  page: Page,
  name: string,
  light: boolean
) {
  const dark = await page.locator("html").evaluate((html) => html.classList.contains("dark"))
  if (dark === light) {
    await page.getByTestId("theme-toggle").click()
  }
  if (light) {
    await expect(page.locator("html")).not.toHaveClass(/dark/)
  } else {
    await expect(page.locator("html")).toHaveClass(/dark/)
  }
  for (const viewport of VIEWPORTS) {
    await page.setViewportSize(viewport)
    await page.waitForTimeout(120)
    const suffix = light ? `light-${viewport.width}x${viewport.height}` : `${viewport.width}x${viewport.height}`
    await page.screenshot({
      path: path.join(OUT_DIR, `${name}-${suffix}.png`),
      animations: "disabled",
    })
  }
}

test.beforeAll(() => {
  mkdirSync(OUT_DIR, { recursive: true })
})

test("real diff review and subagents at three viewports in both themes", async ({
  page,
  request,
}) => {
  const diffRun = await completeRun(request, "[diff] измени known.txt")
  await openRun(page, `diff/${diffRun}`)
  await expect(page.getByTestId("diff-view")).toContainText("BETA")
  await capture(page, "diff", false)
  await capture(page, "diff", true)

  const subagentsRun = await completeRun(request, "[subagent] проверь known.txt")
  await openRun(page, `subagents/${subagentsRun}`)
  await expect(page.getByTestId("subagent-report")).toContainText("Готово")
  await capture(page, "subagents", false)
  await capture(page, "subagents", true)
})
