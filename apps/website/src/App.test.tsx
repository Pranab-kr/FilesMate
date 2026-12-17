import { cleanup, fireEvent, render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, expect, it } from "vitest"
import { App } from "./App"
import { Workspace } from "./Workspace"

afterEach(cleanup)

it("compacts the header on scroll and returns focus when the mobile menu closes", async () => {
  const user = userEvent.setup()
  render(<App />)
  const header = screen.getByRole("banner")
  const toggle = screen.getByRole("button", { name: "Toggle navigation" })
  const previous = window.scrollY
  try {
    window.scrollY = 120
    fireEvent.scroll(window)
    expect(header.dataset.compact).toBe("true")
    await user.click(toggle)
    await user.click(screen.getByRole("link", { name: "Features" }))
    expect(toggle.getAttribute("aria-expanded")).toBe("false")
    await user.click(toggle)
    screen.getByRole("link", { name: "FAQ" }).focus()
    await user.keyboard("{Escape}")
    expect(document.activeElement).toBe(toggle)
    expect(toggle.getAttribute("aria-expanded")).toBe("false")
  } finally {
    window.scrollY = previous
    fireEvent.scroll(window)
  }
  expect(header.dataset.compact).toBe("false")
})

it("leaves destinations empty before sorting and after undo", async () => {
  const user = userEvent.setup()
  render(<Workspace />)
  const demo = within(screen.getByRole("region", { name: /interactive file/i }))
  for (const name of ["Documents", "Pictures", "Audio", "Archives"]) {
    await user.click(demo.getByRole("button", { name }))
    expect(demo.getByRole("heading", { name: `${name} is empty` })).toBeTruthy()
    expect(demo.queryByRole("button", { name: /\.(pdf|jpg|wav|zip)$/ })).toBeNull()
    await user.click(demo.getByRole("button", { name: "Return to Downloads" }))
  }
  await user.click(demo.getByRole("button", { name: "Organize files" }))
  await user.click(demo.getByRole("button", { name: "Undo" }))
  await user.click(demo.getByRole("button", { name: "Pictures" }))
  expect(demo.getByText("Pictures is empty")).toBeTruthy()
})

it("shows exactly which parts of a receipt path change for each action", async () => {
  const user = userEvent.setup()
  render(<App />)
  const example = within(screen.getByRole("region", { name: "Receipt example" }))
  const result = () => example.getByRole("status").textContent
  expect(result()).toBe("Downloads/Receipts/scan_001.pdf")
  await user.click(example.getByRole("button", { name: "Rename" }))
  expect(result()).toBe("Downloads/2026-06-15_Lake-Coffee.pdf")
  await user.click(example.getByRole("button", { name: "Both" }))
  expect(result()).toBe("Downloads/Receipts/2026-06-15_Lake-Coffee.pdf")
})

it("organizes the sample files, opens a folder and restores the batch", async () => {
  const user = userEvent.setup()
  render(<App />)
  const demo = within(screen.getByRole("region", { name: /interactive file/i }))
  await user.click(demo.getByRole("button", { name: "Dark preview" }))
  expect(demo.getByRole("button", { name: "Dark preview" }).getAttribute("aria-pressed")).toBe("true")
  await user.click(demo.getByRole("button", { name: "Organize files" }))
  expect(demo.getByRole("status").textContent).toContain("12 sample files organized")
  await user.click(demo.getByRole("button", { name: /Pictures 3 files/ }))
  expect(demo.getByRole("heading", { name: "Pictures" })).toBeTruthy()
  await user.click(demo.getByRole("button", { name: "IMG_2847.jpg" }))
  expect(demo.getByRole("status").textContent).toContain("boat trip")
  await user.click(demo.getByRole("button", { name: "Undo" }))
  expect(demo.getByRole("button", { name: /Invoice_042.pdf/ })).toBeTruthy()
  expect(demo.getByRole("button", { name: "Organize files" })).toBeTruthy()
})

it("updates a receipt name, filters file contents and undoes duplicate cleanup", async () => {
  const user = userEvent.setup()
  render(<App />)
  await user.click(screen.getByRole("button", { name: "$12.50" }))
  expect(screen.getByText("Lake-Coffee_2026-06-15_$12.50.pdf")).toBeTruthy()
  await user.click(screen.getByRole("button", { name: "File Search" }))
  const query = screen.getByRole("searchbox")
  await user.clear(query)
  await user.type(query, "receipt")
  expect(screen.getByText(/Receipt from Lake Coffee/)).toBeTruthy()
  expect(screen.queryByText(/boat trip/)).toBeNull()
  await user.type(query, " missing")
  expect(screen.getByText(/No sample matches/)).toBeTruthy()
  await user.click(screen.getByRole("button", { name: "Clean Up" }))
  await user.click(screen.getByRole("button", { name: "Move copy to Duplicates" }))
  expect(screen.queryByText("IMG_2847 (1).jpg")).toBeNull()
  await user.click(screen.getByRole("button", { name: "Undo move" }))
  expect(screen.getByText("IMG_2847 (1).jpg")).toBeTruthy()
})

it("offers both installer formats and closes the download chooser on Escape", async () => {
  const user = userEvent.setup()
  render(<App />)
  expect(screen.getAllByRole("link", { name: /Download for Windows/ })[0]?.getAttribute("href")).toMatch(
    /_x64-setup.exe$/,
  )
  const toggle = screen.getByRole("button", { name: "More download options" })
  await user.click(toggle)
  expect(screen.getAllByRole("link", { name: /Linux AppImage/ })[0]?.getAttribute("href")).toMatch(
    /_amd64.AppImage$/,
  )
  await user.keyboard("{Escape}")
  expect(toggle.getAttribute("aria-expanded")).toBe("false")
  expect(document.activeElement).toBe(toggle)
})
