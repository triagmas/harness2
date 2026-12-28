import { defineConfig, devices } from "@playwright/test"

import { resolvePort } from "./playwright.port"

const port = await resolvePort()
process.env.PORT = String(port)
const baseURL = `http://127.0.0.1:${port}`

// Screenshot capture writes tracked evidence and is never part of the normal smoke run.
// Use `npm run screenshots`; the default config ignores screenshots.spec.ts.
export default defineConfig({
  testDir: "./tests",
  testMatch: "**/screenshots*.spec.ts",
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  reporter: [["list"]],
  timeout: 30_000,
  expect: { timeout: 5_000 },
  use: {
    ...devices["Desktop Chrome"],
    baseURL,
    trace: "retain-on-failure",
    colorScheme: "dark",
    viewport: { width: 1440, height: 900 },
  },
  webServer: {
    command: "node tests/fixtures/serve-stack.mjs",
    url: `${baseURL}/api/v1/health`,
    reuseExistingServer: false,
    timeout: 120_000,
    env: { PORT: String(port), HARNESS_PERMISSION_TIMEOUT: "120" },
  },
})
