import * as React from "react"

export type FontSize = "sm" | "md" | "lg"
export type FontFamily = "sans" | "mono"

type AppearanceState = {
  fontSize: FontSize
  fontFamily: FontFamily
  setFontSize: (size: FontSize) => void
  setFontFamily: (family: FontFamily) => void
}

const STORAGE_KEY = "harness-appearance"

const AppearanceContext = React.createContext<AppearanceState | undefined>(
  undefined
)

function readStored(): { fontSize: FontSize; fontFamily: FontFamily } {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) {
      return { fontSize: "md", fontFamily: "sans" }
    }
    const parsed = JSON.parse(raw) as Partial<{
      fontSize: FontSize
      fontFamily: FontFamily
    }>
    const fontSize =
      parsed.fontSize === "sm" || parsed.fontSize === "lg"
        ? parsed.fontSize
        : "md"
    const fontFamily = parsed.fontFamily === "mono" ? "mono" : "sans"
    return { fontSize, fontFamily }
  } catch {
    return { fontSize: "md", fontFamily: "sans" }
  }
}

/**
 * Layout preferences are local UI state, not product settings: they are stored in the browser
 * only and never sent anywhere. There is no API in WEBUI-D1.
 */
export function AppearanceProvider({ children }: { children: React.ReactNode }) {
  const [fontSize, setFontSizeState] = React.useState<FontSize>(
    () => readStored().fontSize
  )
  const [fontFamily, setFontFamilyState] = React.useState<FontFamily>(
    () => readStored().fontFamily
  )

  const persist = React.useCallback(
    (next: { fontSize: FontSize; fontFamily: FontFamily }) => {
      try {
        localStorage.setItem(STORAGE_KEY, JSON.stringify(next))
      } catch {
        // Storage can be unavailable; the preference still applies for this session.
      }
    },
    []
  )

  const setFontSize = React.useCallback(
    (size: FontSize) => {
      setFontSizeState(size)
      persist({ fontSize: size, fontFamily })
    },
    [fontFamily, persist]
  )

  const setFontFamily = React.useCallback(
    (family: FontFamily) => {
      setFontFamilyState(family)
      persist({ fontSize, fontFamily: family })
    },
    [fontSize, persist]
  )

  React.useEffect(() => {
    document.documentElement.dataset.fontSize = fontSize
    document.documentElement.dataset.fontFamily = fontFamily
  }, [fontSize, fontFamily])

  const value = React.useMemo(
    () => ({ fontSize, fontFamily, setFontSize, setFontFamily }),
    [fontSize, fontFamily, setFontSize, setFontFamily]
  )

  return (
    <AppearanceContext.Provider value={value}>
      {children}
    </AppearanceContext.Provider>
  )
}

export function useAppearance() {
  const context = React.useContext(AppearanceContext)
  if (!context) {
    throw new Error("useAppearance must be used within AppearanceProvider")
  }
  return context
}
