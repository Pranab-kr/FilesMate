// Tauri can reject with an ApiError object or a plain transport error.
export function errorMessage(error: unknown): string {
  if (typeof error === "string" && error) return error
  if (error && typeof error === "object" && "message" in error && typeof error.message === "string") {
    return error.message
  }
  return "FilesMate couldn’t finish. Please try again."
}
