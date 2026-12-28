// LAB-R02 screenshot capture: the real built WebUI against a real `harness serve`.
//
// Usage:
//   node scripts/capture-lab.mjs --base http://127.0.0.1:3091 --out /tmp/shots --prefix before
//
// The server root must already hold Laboratory artifacts (M9-A experiment, M9-C review, M9-B
// quarantine record, M9-D pilot report). The script needs no extra dependency: Playwright ships
// with @playwright/test, and Chromium is the existing local browser. It captures the same
// viewports, theme and state for the baseline and the changed revision, and reports the top-bar
// overflow metric at 390 px so a clipped header fails loudly.
import { mkdirSync } from "node:fs"
import { chromium } from "playwright"

function arg(name, fallback) {
  const index = process.argv.indexOf(`--${name}`)
  return index === -1 ? fallback : process.argv[index + 1]
}

const base = arg("base")
const out = arg("out")
const prefix = arg("prefix")
if (!base || !out || !prefix) {
  console.error("usage: node scripts/capture-lab.mjs --base <url> --out <dir> --prefix <label>")
  process.exit(2)
}
mkdirSync(out, { recursive: true })

const candidate = "1a78797aae2b29ce22b578f72332028254ede04700ed57c72451656174be346a"
const pilot = "2026-11-12T02-44-05-pilot-m9d-offline-example"
// Each case is a state the review asked about: overview counts, truncated lists, candidate/review
// context, quarantine preview, the legacy hash aliases and the 390 px top bar. `#/promotion` has
// no run id and therefore no selected-run audit context; the separate `legacy-run` cases capture
// the selected-run indicator. Keep those two claims distinct.
const cases = [
  ["desktop-overview", "/#/laboratory", 1440, 900],
  ["desktop-experiments", "/#/laboratory/experiments", 1440, 900],
  ["desktop-candidates", "/#/laboratory/candidates", 1440, 900],
  ["desktop-quarantine", `/#/laboratory/quarantine/${candidate}`, 1440, 900],
  ["desktop-review", "/#/laboratory/review", 1440, 900],
  ["desktop-promotion", "/#/promotion", 1440, 900],
  ["desktop-promotion-legacy-run", "/#/promotion/legacy-run", 1440, 900],
  ["desktop-pilot", `/#/laboratory/pilot/${pilot}`, 1440, 900],
  ["mobile-overview", "/#/laboratory", 390, 844],
  ["mobile-candidates", "/#/laboratory/candidates", 390, 844],
  ["mobile-quarantine", `/#/laboratory/quarantine/${candidate}`, 390, 844],
  ["mobile-experiments", "/#/laboratory/experiments", 390, 844],
  ["mobile-promotion", "/#/promotion", 390, 844],
  ["mobile-promotion-legacy-run", "/#/promotion/legacy-run", 390, 844],
]

const browser = await chromium.launch({ headless: true })
let failed = false
const topBar = '[data-testid="top-bar"]'
for (const [name, path, width, height] of cases) {
  const context = await browser.newContext({ viewport: { width, height }, colorScheme: "dark" })
  const page = await context.newPage()
  const errors = []
  page.on("pageerror", (error) => errors.push(`pageerror: ${error.message}`))
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(`console: ${message.text()}`)
  })
  await page.goto(`${base}${path}`, { waitUntil: "networkidle" })
  await page.evaluate(() => document.fonts.ready)
  await page.waitForTimeout(400)
  // The preview card sits below the fold; its line labels and escaping are the evidence.
  if (name.includes("quarantine")) {
    await page.getByText("Quoted preview").scrollIntoViewIfNeeded()
    await page.waitForTimeout(200)
  }
  const metrics = await page.evaluate((selector) => {
    const element = document.querySelector(selector)
    if (!element) return { topBar: null }
    const rect = element.getBoundingClientRect()
    return {
      topBar: {
        left: Math.round(rect.left),
        right: Math.round(rect.right),
        width: Math.round(rect.width),
        scrollWidth: element.scrollWidth,
        clientWidth: element.clientWidth,
      },
    }
  }, topBar)
  const documentWidth = await page.evaluate(() => document.documentElement.scrollWidth)
  await page.screenshot({ path: `${out}/${prefix}-${name}.png` })
  const overflow = documentWidth > width
  const bar = metrics.topBar
  const clipped =
    bar !== null && (bar.left < 0 || bar.right > width || bar.scrollWidth > bar.clientWidth + 1)
  console.log(
    `${name} ${width}x${height} document_overflow=${overflow} topbar=${JSON.stringify(bar)} clipped=${clipped} errors=${errors.length ? JSON.stringify(errors) : "none"}`
  )
  if (errors.length || overflow || clipped) failed = true
  await context.close()
}
await browser.close()
process.exit(failed ? 1 : 0)
