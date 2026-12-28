import { StrictMode } from "react"
import { createRoot } from "react-dom/client"

import "./index.css"
import "sonner/dist/styles.css"
import App from "./App.tsx"
import { AppearanceProvider } from "@/components/appearance-provider.tsx"
import { ThemeProvider } from "@/components/theme-provider.tsx"
import { TooltipProvider } from "@/components/ui/tooltip.tsx"

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ThemeProvider defaultTheme="dark" storageKey="harness-theme">
      <AppearanceProvider>
        <TooltipProvider delay={250}>
          <App />
        </TooltipProvider>
      </AppearanceProvider>
    </ThemeProvider>
  </StrictMode>
)
