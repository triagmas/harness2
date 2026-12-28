#!/usr/bin/env node
/**
 * Verifies the Graphite Blue tokens in src/index.css against WCAG 2.1 contrast minimums:
 * 4.5:1 for normal text, 3:1 for focus rings and other non-text UI.
 * The tokens are the single source of truth, so this check needs no browser and no build.
 */
import { readFileSync } from "node:fs"

const css = readFileSync(new URL("../src/index.css", import.meta.url), "utf8")

function block(selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
  const match = css.match(new RegExp(`\\n${escaped} \\{([\\s\\S]*?)\\n\\}`))
  if (!match) {
    throw new Error(`Cannot find ${selector} in index.css`)
  }
  const tokens = {}
  for (const [, name, value] of match[1].matchAll(
    /--([\w-]+):\s*#([0-9a-fA-F]{6})/g
  )) {
    tokens[name] = value
  }
  return tokens
}

function luminance(hex) {
  const channels = [0, 2, 4].map((offset) => {
    const value = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255
    return value <= 0.03928
      ? value / 12.92
      : ((value + 0.055) / 1.055) ** 2.4
  })
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]
}

function contrast(a, b) {
  const [light, dark] = [luminance(a), luminance(b)].sort((x, y) => y - x)
  return (light + 0.05) / (dark + 0.05)
}

const PAIRS = [
  ["foreground", "background", "text", 4.5],
  ["foreground", "card", "text", 4.5],
  ["foreground", "panel", "text", 4.5],
  ["muted-foreground", "background", "text", 4.5],
  ["muted-foreground", "card", "text", 4.5],
  ["muted-foreground", "muted", "text", 4.5],
  ["muted-foreground", "accent", "text", 4.5],
  ["secondary-foreground", "secondary", "text", 4.5],
  ["sidebar-foreground", "sidebar", "text", 4.5],
  ["code-foreground", "code", "text", 4.5],
  ["primary-foreground", "primary", "text", 4.5],
  ["primary", "background", "text", 4.5],
  ["destructive", "card", "text", 4.5],
  ["success", "card", "text", 4.5],
  ["warning", "card", "text", 4.5],
  ["diff-add-foreground", "diff-add", "text", 4.5],
  ["diff-del-foreground", "diff-del", "text", 4.5],
  ["diff-hunk-foreground", "diff-hunk", "text", 4.5],
  ["ring", "background", "ui", 3],
  ["ring", "card", "ui", 3],
  ["ring", "panel", "ui", 3],
  ["primary", "panel", "ui", 3],
]

const themes = { light: block(":root"), dark: block(".dark") }
let failures = 0

for (const [theme, tokens] of Object.entries(themes)) {
  console.log(`\n${theme.toUpperCase()}`)
  for (const [fg, bg, kind, minimum] of PAIRS) {
    if (!tokens[fg] || !tokens[bg]) {
      console.log(`FAIL  ${fg}/${bg} — missing token`)
      failures += 1
      continue
    }
    const ratio = contrast(tokens[fg], tokens[bg])
    const pass = ratio >= minimum
    if (!pass) {
      failures += 1
    }
    console.log(
      `${pass ? "PASS" : "FAIL"}  ${fg.padEnd(20)} on ${bg.padEnd(20)} ${ratio
        .toFixed(2)
        .padStart(5)}:1  (min ${minimum}:1, ${kind})`
    )
  }
}

console.log(
  failures === 0
    ? `\nOK: ${PAIRS.length * 2} pairs pass WCAG contrast minimums.`
    : `\nFAILED: ${failures} pair(s) below the minimum.`
)
process.exit(failures === 0 ? 0 : 1)
