import { mkdirSync } from "node:fs"
import path from "node:path"

import { expect, test, type APIRequestContext, type Page } from "@playwright/test"

/**
 * D3 evidence: the real interactive approval card coming from the Rust server and the local stub.
 * Captured by `npm run screenshots:d3`; never part of `test:ui`, so tracked PNGs only change when a
 * human asks for a new capture.
 */
const VIEWPORTS = [
  { width: 1280, height: 800 },
  { width: 1440, height: 900 },
  { width: 1920, height: 1080 },
] as const

const OUT_DIR = path.resolve(process.cwd(), "../docs/webui-d3/screenshots")
const MESSAGE = "[ask] запиши доказательство после разрешения"
/** R01 evidence: the tail after 2000 chars is invisible in the preview but would execute. */
const LONG_MESSAGE = "[ask-long] запиши доказательство после разрешения"

test.use({ reducedMotion: "reduce" })

async function pendingRun(
  request: APIRequestContext,
  message = MESSAGE
): Promise<string> {
  const response = await request.post("/api/v1/runs", {
    headers: {
      "Content-Type": "application/json",
      "Idempotency-Key": `d3-shots-${Date.now()}-${Math.random().toString(36).slice(2)}`,
      "X-Harness-CSRF": "1",
    },
    data: { message },
  })
  expect(response.status()).toBe(202)
  const { run_id } = (await response.json()) as { run_id: string }
  for (let attempt = 0; attempt < 200; attempt += 1) {
    const body = (await (await request.get(`/api/v1/runs/${run_id}`)).json()) as {
      events: Array<{ type: string }>
    }
    if (body.events.some((event) => event.type === "permission.requested")) {
      return run_id
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
  throw new Error("the run never asked for permission")
}

/** Free the run slot after a capture: an unanswered card is a deliberate screenshot state. */
async function deny(request: APIRequestContext, runId: string) {
  const body = (await (await request.get(`/api/v1/runs/${runId}`)).json()) as {
    events: Array<{ type: string; payload: { request_id?: string } }>
  }
  const requestId = body.events.find(
    (event) => event.type === "permission.requested"
  )?.payload.request_id
  expect(requestId).toBeTruthy()
  const response = await request.post(
    `/api/v1/runs/${runId}/permissions/${requestId}/resolve`,
    {
      headers: { "Content-Type": "application/json", "X-Harness-CSRF": "1" },
      data: { decision: "deny" },
    }
  )
  expect(response.status()).toBe(200)
}

async function openPending(page: Page, runId: string) {
  await page.goto("/#/chat")
  await expect(page.getByTestId("top-bar")).toBeVisible()
  await page.evaluate(() => document.fonts.ready)
  await page.getByTestId(`session-${runId}`).click()
  const card = page.getByTestId("permission-card").last()
  await expect(card).toBeVisible()
  await expect(card).toHaveAttribute("data-permission-state", "pending")
  await page.waitForTimeout(150)
}

test.beforeAll(() => {
  mkdirSync(OUT_DIR, { recursive: true })
})

test("pending permission at three viewports in both themes", async ({
  page,
  request,
}) => {
  const runId = await pendingRun(request)
  await openPending(page, runId)

  for (const viewport of VIEWPORTS) {
    await page.setViewportSize(viewport)
    await page.waitForTimeout(100)
    await page.screenshot({
      path: path.join(
        OUT_DIR,
        `permission-pending-${viewport.width}x${viewport.height}.png`
      ),
      animations: "disabled",
    })
  }

  await page.getByTestId("theme-toggle").click()
  await expect(page.locator("html")).not.toHaveClass(/dark/)
  for (const viewport of VIEWPORTS) {
    await page.setViewportSize(viewport)
    await page.waitForTimeout(100)
    await page.screenshot({
      path: path.join(
        OUT_DIR,
        `permission-pending-light-${viewport.width}x${viewport.height}.png`
      ),
      animations: "disabled",
    })
  }

  await deny(request, runId)
})

test("R01: a truncated preview requires revealing the exact full call", async ({
  page,
  request,
}) => {
  const runId = await pendingRun(request, LONG_MESSAGE)
  await openPending(page, runId)
  const card = page.getByTestId("permission-card").last()
  await expect(card.getByTestId("permission-truncated-warning")).toBeVisible()
  await expect(card.getByTestId("permission-preview")).toHaveCount(0)
  await page.screenshot({
    path: path.join(OUT_DIR, "r01-truncated-preview-after-1440x900.png"),
    animations: "disabled",
  })

  await card.getByTestId("permission-reveal").click()
  const dialog = page.getByTestId("permission-dialog")
  await expect(dialog).toBeVisible()
  await expect(dialog.getByTestId("permission-full-call")).toContainText(
    "printf approved >> permission-proof.txt"
  )
  // Show the tail after the old 2000-char cut, exactly the part the truncated preview hid.
  await dialog
    .getByTestId("permission-full-call")
    .evaluate((element) => element.scrollIntoView({ block: "end" }))
  await page.waitForTimeout(150)
  await page.screenshot({
    path: path.join(OUT_DIR, "r01-full-call-after-1440x900.png"),
    animations: "disabled",
  })

  await deny(request, runId)
})
