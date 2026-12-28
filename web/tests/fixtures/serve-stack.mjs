/**
 * Same-origin E2E stack for Playwright: the real `harness serve` (Axum API + built WebUI) and the
 * deterministic loopback OpenAI-compatible stub. Nothing here contacts a cloud endpoint; the only
 * model credentials are a marker that never reaches the browser.
 *
 * The project root is disposable: a copy of `.harness/` and `AGENTS.md`, with the denial rule kept
 * narrow (`bash:echo denied*`). `[denied]` therefore stays a hard Deny and `[ask]` reaches the real
 * interactive approval round-trip instead of being refused by the core before any question.
 */
import { spawn } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"

const repo = path.resolve(import.meta.dirname, "../../..")
const webDist = process.env.HARNESS_WEB_DIST
  ? path.resolve(process.env.HARNESS_WEB_DIST)
  : path.join(repo, "web", "dist")
const bin = (name) =>
  path.join(repo, "target", "debug", process.platform === "win32" ? `${name}.exe` : name)
const port = Number(process.env.PORT ?? 4173)
const base = `http://127.0.0.1:${port}`

if (!fs.existsSync(webDist)) {
  console.error("web/dist is missing: run `npm run build` before the UI tests")
  process.exit(1)
}
for (const name of ["harness", "harness-stub"]) {
  if (!fs.existsSync(bin(name))) {
    console.error(
      `missing ${bin(name)}: run \`cargo build --bins\` before the UI tests`
    )
    process.exit(1)
  }
}

const scratch = fs.mkdtempSync(path.join(os.tmpdir(), "harness-webui-e2e-"))
// A stable basename keeps screenshots readable; the unique parent keeps runs disposable.
const root = path.join(scratch, "webui-d4-demo")
// Tests need the same disposable project root to exercise real journal failures. The path is
// per-port so a parallel run on another port cannot read another project's files.
const rootFile = path.join(os.tmpdir(), `harness-webui-e2e-root-${port}.txt`)
fs.mkdirSync(root)
fs.cpSync(path.join(repo, ".harness"), path.join(root, ".harness"), {
  recursive: true,
})
fs.copyFileSync(path.join(repo, "AGENTS.md"), path.join(root, "AGENTS.md"))
fs.writeFileSync(
  path.join(root, ".harness", "permissions.yaml"),
  'deny:\n  - "bash:echo denied*"\nallow:\n  - "read:*"\n  - "recall:*"\n  - "task:*"\n  - "write:*"\n  - "edit:*"\n'
)
// A known file for D4: `[diff]` edits exactly this, so the screen can be checked against disk.
fs.writeFileSync(path.join(root, "known.txt"), "alpha\nbeta\ngamma\n")
fs.writeFileSync(rootFile, root)

const children = []
function killAll() {
  for (const child of children) {
    if (!child.killed) {
      child.kill()
    }
  }
  fs.rmSync(scratch, { recursive: true, force: true })
}

for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) {
  process.on(signal, () => {
    killAll()
    process.exit(0)
  })
}
process.on("exit", killAll)

function readLine(child, name, timeoutMs = 20_000) {
  return new Promise((resolve, reject) => {
    let buffer = ""
    const timer = setTimeout(() => {
      reject(new Error(`${name}: no startup line within ${timeoutMs}ms`))
    }, timeoutMs)
    child.stdout.on("data", (chunk) => {
      buffer += chunk.toString()
      const newline = buffer.indexOf("\n")
      if (newline >= 0) {
        clearTimeout(timer)
        resolve(buffer.slice(0, newline).trim())
      }
    })
    child.on("error", (error) => {
      clearTimeout(timer)
      reject(error)
    })
    child.on("exit", (code) => {
      clearTimeout(timer)
      reject(new Error(`${name} exited with code ${code} before startup`))
    })
  })
}

function start(name, command, args, env = {}) {
  const child = spawn(command, args, {
    cwd: repo,
    env: { ...process.env, ...env },
    stdio: ["ignore", "pipe", "inherit"],
  })
  children.push(child)
  return { child, line: readLine(child, name) }
}

async function waitForHealth() {
  for (let attempt = 0; attempt < 200; attempt += 1) {
    try {
      const response = await fetch(`${base}/api/v1/health`)
      if (response.ok) {
        return
      }
    } catch {
      // The server is still binding.
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
  throw new Error("harness serve did not become healthy")
}

try {
  const stub = start("stub", bin("harness-stub"), ["--port", "0"])
  const stubLine = await stub.line
  const stubUrl = stubLine.replace(/^stub:\s*/, "")

  const server = start(
    "serve",
    bin("harness"),
    [
      "serve",
      "--root",
      root,
      "--port",
      String(port),
      "--web",
      webDist,
      "--max-steps",
      "4",
      // Short enough for the timeout UI test, long enough for a human-speed approval or reload.
      // Screenshot runs set HARNESS_PERMISSION_TIMEOUT higher so a card stays pending while the
      // capture walks all viewports and themes.
      "--permission-timeout",
      process.env.HARNESS_PERMISSION_TIMEOUT ?? "12",
    ],
    {
      HARNESS_BASE_URL: stubUrl,
      HARNESS_API_KEY: "e2e-stub-key-not-a-secret",
      HARNESS_MODEL: "e2e-stub-model",
      HARNESS_HTTP_TIMEOUT: "20",
    }
  )
  await server.line
  await waitForHealth()
  console.log(`webui e2e stack ready on ${base} (root ${root})`)

  // Keep the process alive until Playwright stops it.
  setInterval(() => {}, 1 << 30)
} catch (error) {
  console.error(error instanceof Error ? error.message : error)
  killAll()
  process.exit(1)
}
