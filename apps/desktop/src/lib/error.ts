// Tauri can reject with an ApiError object or a plain transport error.
export function errorMessage(error: unknown): string {
  if (typeof error === "string" && error) return error
  if (error && typeof error === "object" && "message" in error && typeof error.message === "string") {
    const code = "code" in error && typeof error.code === "string" ? error.code : ""
    return code ? `${code} · ${error.message}` : error.message
  }
  return "The desktop engine could not complete this request."
}
