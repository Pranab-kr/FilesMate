import { StrictMode } from "react"
import { createRoot } from "react-dom/client"
import { App } from "./App"
import "./style.css"
import "./art.css"
import "./workspace.css"
import "./features.css"
import "./motion.css"

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
