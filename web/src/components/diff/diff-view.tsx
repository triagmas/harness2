import { cn } from "cn"

import type { ChangedFile, DiffLine } from "@/mocks/diffs"

type Line = {
  kind: "add" | "del" | "context" | "meta"
  text: string
  old: number | null
  new: number | null
}

type Hunk = { header: string; lines: Line[] }

type ParsedDiff = { fileHeaders: string[]; hunks: Hunk[] }

const HUNK_HEADER = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/

/**
 * Splits the unified diff the server produced. It never re-derives a diff from file contents: the
 * API artifact is the only source, so the screen cannot show a change the run did not record.
 */
export function parseUnifiedDiff(text: string): ParsedDiff {
  const hunks: Hunk[] = []
  const fileHeaders: string[] = []
  let hunk: Hunk | null = null
  let oldLine = 0
  let newLine = 0
  for (const raw of text.split("\n")) {
    if (raw.startsWith("--- ") || raw.startsWith("+++ ")) {
      fileHeaders.push(raw)
      continue
    }
    const match = HUNK_HEADER.exec(raw)
    if (match) {
      hunk = { header: raw, lines: [] }
      hunks.push(hunk)
      oldLine = Number(match[1])
      newLine = Number(match[2])
      continue
    }
    if (!hunk || raw.startsWith("\\ No newline")) {
      continue
    }
    if (raw.startsWith("+")) {
      hunk.lines.push({ kind: "add", text: raw.slice(1), old: null, new: newLine++ })
    } else if (raw.startsWith("-")) {
      hunk.lines.push({ kind: "del", text: raw.slice(1), old: oldLine++, new: null })
    } else if (raw.startsWith(" ")) {
      hunk.lines.push({
        kind: "context",
        text: raw.slice(1),
        old: oldLine++,
        new: newLine++,
      })
    } else if (raw.length > 0) {
      hunk.lines.push({ kind: "meta", text: raw, old: null, new: null })
    }
  }
  return { fileHeaders, hunks }
}

function Row({ line }: { line: Line }) {
  const isAdd = line.kind === "add"
  const isDel = line.kind === "del"
  return (
    <tr
      className={cn(
        isAdd && "bg-diff-add text-diff-add-foreground",
        isDel && "bg-diff-del text-diff-del-foreground",
        line.kind === "context" && "text-foreground/90",
        line.kind === "meta" && "text-muted-foreground"
      )}
    >
      <td className="w-10 border-r border-border/60 px-1.5 text-right align-top text-[0.75rem] text-muted-foreground select-none tabular-nums">
        {line.old ?? ""}
      </td>
      <td className="w-10 border-r border-border/60 px-1.5 text-right align-top text-[0.75rem] text-muted-foreground select-none tabular-nums">
        {line.new ?? ""}
      </td>
      <td
        className={cn(
          "w-5 px-1 text-center align-top select-none",
          isAdd && "text-success",
          isDel && "text-destructive"
        )}
        aria-hidden="true"
      >
        {isAdd ? "+" : isDel ? "−" : " "}
      </td>
      <td className="py-0 pr-3 pl-1 align-top break-words whitespace-pre-wrap">
        {line.text || " "}
      </td>
    </tr>
  )
}

export function UnifiedDiff({
  diff,
  truncated,
}: {
  diff: string
  truncated: boolean
}) {
  const parsed = parseUnifiedDiff(diff)
  if (parsed.hunks.length === 0) {
    return (
      <p
        className="rounded-md border bg-card p-3 text-[0.75rem] text-muted-foreground"
        data-testid="diff-empty"
      >
        Тело диффа пустое: сервер не нашёл текстовых строк для сравнения.
      </p>
    )
  }
  return (
    <div className="space-y-3" data-testid="diff-view">
      {parsed.hunks.map((hunk, index) => (
        <div
          key={`${hunk.header}-${index}`}
          className="overflow-hidden rounded-md border bg-card"
          data-testid="diff-hunk"
        >
          <div className="border-b bg-diff-hunk px-3 py-1.5 font-mono text-[0.75rem] text-diff-hunk-foreground">
            {hunk.header}
          </div>
          <table className="w-full table-fixed border-collapse font-mono text-[0.75rem] leading-[1.65]">
            <tbody>
              {hunk.lines.map((line, lineIndex) => (
                <Row key={`${index}-${lineIndex}`} line={line} />
              ))}
            </tbody>
          </table>
        </div>
      ))}
      {truncated ? (
        <p
          className="rounded-md border border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning"
          data-testid="diff-truncated"
        >
          Дифф больше лимита API и показан частично. Полный текст — в артефакте прогона на
          диске.
        </p>
      ) : null}
    </div>
  )
}


/** The static demo's precomputed hunks. Only `diff-demo.tsx` imports this; real data never does. */
export function DiffView({ file }: { file: ChangedFile }) {
  return (
    <div className="space-y-3" data-testid="diff-view">
      {file.hunks.map((hunk) => (
        <div
          key={hunk.header}
          className="overflow-hidden rounded-md border bg-card"
        >
          <div className="border-b bg-diff-hunk px-3 py-1.5 font-mono text-[0.75rem] text-diff-hunk-foreground">
            {hunk.header}
          </div>
          <table className="w-full table-fixed border-collapse font-mono text-[0.75rem] leading-[1.65]">
            <tbody>
              {hunk.lines.map((line: DiffLine, index: number) => (
                <tr
                  key={`${hunk.header}-${index}`}
                  className={cn(
                    line.kind === "add" && "bg-diff-add text-diff-add-foreground",
                    line.kind === "del" && "bg-diff-del text-diff-del-foreground"
                  )}
                >
                  <td className="w-9 border-r border-border/60 px-1.5 text-right align-top text-[0.75rem] text-muted-foreground select-none tabular-nums">
                    {line.old ?? ""}
                  </td>
                  <td className="w-9 border-r border-border/60 px-1.5 text-right align-top text-[0.75rem] text-muted-foreground select-none tabular-nums">
                    {line.new ?? ""}
                  </td>
                  <td className="w-5 px-1 text-center align-top select-none">
                    {line.kind === "add" ? "+" : line.kind === "del" ? "−" : " "}
                  </td>
                  <td className="py-0 pr-3 pl-1 align-top break-words whitespace-pre-wrap">
                    {line.text || " "}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ))}
    </div>
  )
}
