import * as React from "react"

import { ChatWorkspace } from "@/components/chat/chat-workspace"
import { DiffWorkspace } from "@/components/diff/diff-workspace"
import { LaboratoryWorkspace } from "@/components/laboratory/laboratory-workspace"
import { PromotionWorkspace } from "@/components/promotion/promotion-workspace"
import { SubagentsWorkspace } from "@/components/subagents/subagents-workspace"
import { UndoWorkspace } from "@/components/undo/undo-workspace"
import { TopBar } from "@/components/top-bar"
import { Toaster } from "@/components/ui/sonner"
import { BackendProvider } from "@/lib/backend"
import { readHashQuery, routeLabel, useRoute } from "@/lib/router"

export function App() {
  const route = useRoute()
  const ownerLogin = route === "promotion" && Boolean(readHashQuery("login"))

  React.useEffect(() => {
    document.title = `${routeLabel(route)} — Harness² WebUI D5`
  }, [route])

  return (
    <BackendProvider>
      <div className="flex h-svh flex-col overflow-hidden bg-background text-foreground">
        <a
          href="#main-content"
          className="sr-only focus:not-sr-only focus:absolute focus:top-2 focus:left-2 focus:z-50 focus:rounded focus:bg-primary focus:px-3 focus:py-1.5 focus:text-primary-foreground"
        >
          К содержимому
        </a>
        <TopBar />
        <main
          id="main-content"
          className="min-h-0 flex-1 overflow-hidden"
          data-testid={`screen-${route}`}
        >
          {route === "chat" ? <ChatWorkspace /> : null}
          {route === "diff" ? <DiffWorkspace /> : null}
          {route === "subagents" ? <SubagentsWorkspace /> : null}
          {route === "undo" ? <UndoWorkspace /> : null}
          {route === "laboratory" ? <LaboratoryWorkspace /> : null}
          {route === "promotion" && ownerLogin ? <PromotionWorkspace /> : null}
          {route === "promotion" && !ownerLogin ? <LaboratoryWorkspace /> : null}
          {route === "pilot" ? <LaboratoryWorkspace /> : null}
        </main>
        <Toaster position="bottom-right" closeButton />
      </div>
    </BackendProvider>
  )
}

export default App
