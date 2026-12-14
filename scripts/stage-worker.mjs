import { copyFileSync, renameSync, rmSync } from "node:fs"
import { dirname, resolve } from "node:path"
import { fileURLToPath } from "node:url"

// Cargo can reuse the desktop build after a different profile overwrote
// externalBin. Restore the worker built by build.rs just before packaging.
const root = resolve(dirname(fileURLToPath(import.meta.url)), "..")
const target = process.env.TAURI_ENV_TARGET_TRIPLE
if (!target || !/^[\w.-]+$/.test(target)) throw new Error("Missing or invalid Tauri target triple")
const profile = process.env.TAURI_ENV_DEBUG === "true" ? "debug" : "release"
const suffix = target.includes("windows") ? ".exe" : ""
const source = resolve(root, "target/worker-sidecar", target, profile, `filesmate-worker${suffix}`)
const staged = resolve(root, "apps/desktop/src-tauri/binaries", `filesmate-worker-${target}${suffix}`)
const temporary = `${staged}.${process.pid}.tmp`
try {
  copyFileSync(source, temporary)
  renameSync(temporary, staged)
  console.log(`Staged ${profile} worker for ${target}`)
} finally {
  rmSync(temporary, { force: true })
}
