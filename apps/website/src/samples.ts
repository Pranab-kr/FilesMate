import cabin from "./assets/cabin.jpg"
import boat from "./assets/boat.jpg"
import hills from "./assets/hills.jpg"

export const folders = ["Documents", "Pictures", "Audio", "Archives"] as const
export type Category = (typeof folders)[number]
export type Sample = {
  name: string
  folder: Category
  type: string
  description: string
  image?: string
}

export const samples: Sample[] = [
  {
    name: "Invoice_042.pdf",
    folder: "Documents",
    type: "PDF",
    description: "Invoice from Pine Studio for the June website design.",
  },
  {
    name: "IMG_2847.jpg",
    folder: "Pictures",
    type: "JPG",
    description: "A boat trip on a mountain lake in Italy.",
    image: boat,
  },
  {
    name: "Meeting_notes.docx",
    folder: "Documents",
    type: "DOC",
    description: "Project launch meeting with the design team.",
  },
  {
    name: "Recording_01.wav",
    folder: "Audio",
    type: "WAV",
    description: "An audio recording of the project kick-off meeting.",
  },
  {
    name: "DSC_0092.jpg",
    folder: "Pictures",
    type: "JPG",
    description: "A cabin by a mountain lake in Italy.",
    image: cabin,
  },
  {
    name: "Budget_2026.xlsx",
    folder: "Documents",
    type: "XLS",
    description: "Travel budget for the Italy trip.",
  },
  {
    name: "Project_v2.zip",
    folder: "Archives",
    type: "ZIP",
    description: "A compressed folder of project files.",
  },
  {
    name: "scan_001.pdf",
    folder: "Documents",
    type: "PDF",
    description: "Receipt from Lake Coffee for $12.50 on June 15, 2026.",
  },
  {
    name: "IMG_0043.jpg",
    folder: "Pictures",
    type: "JPG",
    description: "A sunset in the hills of Scotland.",
    image: hills,
  },
  {
    name: "Voice_memo.wav",
    folder: "Audio",
    type: "WAV",
    description: "An audio note about the next trip to Italy.",
  },
  {
    name: "Brief_final.docx",
    folder: "Documents",
    type: "DOC",
    description: "Design brief for the studio website.",
  },
  {
    name: "Backup.zip",
    folder: "Archives",
    type: "ZIP",
    description: "A compressed folder of last year's invoices.",
  },
]

export const filesIn = (folder: Category) => samples.filter((file) => file.folder === folder)
