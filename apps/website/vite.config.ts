import tailwindcss from "@tailwindcss/vite"
import react from "@vitejs/plugin-react"
import { defineConfig } from "vitest/config"

export default defineConfig(({ command, isPreview }) => ({
  base: command === "build" || isPreview ? "/FilesMate/" : "/",
  plugins: [react(), tailwindcss()],
  test: { environment: "jsdom" },
}))
