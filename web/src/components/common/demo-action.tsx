import * as React from "react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"

type DemoActionProps = React.ComponentProps<typeof Button> & {
  /** What this control would do in a product with a connected backend. */
  demo: string
}

/**
 * A control that intentionally has no backend. It always says so instead of pretending the
 * action happened; WEBUI-D1 is a static design foundation, not a product API.
 */
export function DemoAction({
  demo,
  onClick,
  children,
  ...props
}: DemoActionProps) {
  return (
    <Button
      {...props}
      data-demo="true"
      onClick={(event) => {
        onClick?.(event)
        toast.info("Демо-действие", {
          description: `${demo}. API и backend не подключены — действие не выполнено.`,
          duration: 3200,
        })
      }}
    >
      {children}
    </Button>
  )
}

export function DemoNote({
  children,
  className,
}: {
  children: React.ReactNode
  className?: string
}) {
  return (
    <p className={className ?? "text-[0.75rem] leading-[1.35] text-muted-foreground"}>
      {children}
    </p>
  )
}
