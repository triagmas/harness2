import { cn } from "cn"

export function BrandMark({ className }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 32 32"
      aria-hidden="true"
      className={cn("size-6", className)}
    >
      <rect width="32" height="32" rx="8" className="fill-panel" />
      <path
        d="M8 9v14M8 16h7M15 9v14"
        stroke="var(--primary)"
        strokeWidth="2.5"
        strokeLinecap="round"
      />
      <path
        d="M20 11l3-2v10"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
        fill="none"
      />
    </svg>
  )
}

export function Brand() {
  return (
    <div className="flex shrink-0 items-center gap-2">
      <BrandMark />
      <span className="font-heading text-[0.9375rem] leading-none font-semibold tracking-tight">
        harness<sup className="ml-0.5 text-[0.7em]">2</sup>
      </span>
      <span className="hidden rounded border border-border px-1 py-px text-[0.75rem] leading-none font-medium tracking-wide text-muted-foreground uppercase sm:inline">
        D5
      </span>
    </div>
  )
}
