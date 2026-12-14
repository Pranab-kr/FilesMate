"""Build a new disposable FilesMate demo on Windows. Never reuse a directory.

Run: py -3 scripts/create_demo.py
Requires Pillow, PyMuPDF, python-docx, python-pptx, Windows Speech and FFmpeg.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time
import zipfile

import pymupdf
from docx import Document
from PIL import Image, ImageDraw, ImageFont
from pptx import Presentation


def pdf(path, pages):
    with pymupdf.open() as doc:
        for heading, body in pages:
            page = doc.new_page()
            page.insert_text((50, 70), heading, fontsize=22)
            page.insert_text((50, 116), body, fontsize=14)
        doc.save(path)


def pictures(folder):
    scene = Image.new("RGB", (1200, 800), "#bce5f8")
    draw = ImageDraw.Draw(scene)
    draw.ellipse((850, 70, 990, 210), fill="#ffce60")
    draw.polygon([(0, 475), (320, 75), (560, 340), (745, 165), (1200, 475)], "#476579")
    draw.polygon([(212, 210), (320, 75), (432, 200), (340, 165)], "white")
    draw.rectangle((0, 470, 1200, 800), "#339ab7")
    draw.polygon([(460, 622), (780, 622), (720, 683), (510, 683)], "#b63420")
    draw.line((600, 614, 600, 327), "#382b20", 8)
    draw.polygon([(615, 344), (755, 594), (615, 594)], "white")
    draw.polygon([(585, 399), (467, 594), (585, 594)], "#ffe5bf")
    exif = Image.Exif()
    exif[271], exif[272], exif[36867] = "Demo", "Lake Camera", "2026:04:12 09:35:41"
    scene.save(folder / "IMG_4432.jpg", quality=96, exif=exif)
    scene.resize((900, 600)).save(folder / "HZZ7NedaQAAvcfB.jpg", quality=86)
    font = ImageFont.truetype("arial.ttf", 48)
    for stamp, title in [("183944", "Project Dashboard"), ("184854", "Travel Budget")]:
        image = Image.new("RGB", (1080, 620), "white")
        draw = ImageDraw.Draw(image)
        draw.text((55, 42), title, font=font, fill="#172826")
        draw.text((55, 130), "Weekly report     2025-02-05", font=font, fill="#32564e")
        for i, height in enumerate([170, 240, 130, 285, 195, 320]):
            x = 60 + i * 162
            draw.rectangle((x, 550-height, x+96, 550), "#237e68")
        image.save(folder / f"Screenshot 2026-11-27 {stamp}.png")
    for ext in ["pdf", "png"]:
        source = Path(__file__).resolve().parents[1] / "crates/filesmate-core/tests/fixtures" / f"receipt.{ext}"
        shutil.copyfile(source, folder / f"scan_9001.{ext}")


def media(folder):
    wav = folder / "Voice note 01.wav"
    subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", """
        $ErrorActionPreference='Stop'
        Add-Type -AssemblyName System.Speech
        $voice = [System.Speech.Synthesis.SpeechSynthesizer]::new()
        try {
            $voice.SetOutputToWaveFile($env:DEMO_WAV)
            $voice.Speak('The lighthouse project meeting is on Friday. Please bring the blue notebook.')
        } finally { $voice.Dispose() }
    """], env={**os.environ, "DEMO_WAV": str(wav)}, check=True)
    for args in [
        ["-i", wav, folder / "meeting.mp3"],
        ["-loop", "1", "-framerate", "5", "-i", folder.parent / "Pictures/IMG_4432.jpg",
         "-i", wav, "-shortest", "-c:v", "libx264", "-pix_fmt", "yuv420p",
         "-c:a", "aac", folder / "clip.mp4"],
    ]:
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-n", *args], check=True)


def build(root):
    root.mkdir(exist_ok=False)
    data = root / "Samples"
    for name in ["Bills", "Work", "Pictures", "Recordings", "Cleanup", "Tricky", "Inbox", "Work/Nested"]:
        (data / name).mkdir(parents=True)
    (root / "Exports").mkdir()
    bills = data / "Bills"
    invoice = ("Acme Cloud Services", "TAX INVOICE\nInvoice Number: INV-2026-0412\n"
               "Invoice Date: 2026-03-15\nHosting services\nAmount Due: USD 249.00")
    pdf(bills / "download_1.pdf", [invoice])
    for i, (vendor, amount) in enumerate([
        ("Nordic Roasters", "EUR 18.50"), ("Paper Trail", "USD 12.50"),
        ("Maple Studio", "INR 1,23,456.78"), ("Harbor Books", "USD 1,250.00")
    ]):
        (bills / f"receipt_{i}.txt").write_text(
            f"{vendor}\nPayment Receipt\nReceipt #: REC-8841{i}\nDate: 2026-03-2{i}\nTotal Paid: {amount}\n",
            encoding="utf-8")
    work = data / "Work"
    pdf(work / "bundle.pdf", [
        ("Travel itinerary", "Train to Oslo at 08:45.\nBooking reference: FM5317"),
        ("Travel itinerary - page 2", "Return train on Friday at 17:30."),
        ("Garden workshop", "Bring sunflower seeds and a watering can."),
        ("Garden workshop - page 2", "Meet in the greenhouse at noon.")
    ])
    (work / "Nested/notes – café 東京.md").write_text(
        "# Juniper launch\nThe Juniper launch meeting is on Thursday at 10 AM.\n"
        "Mira will deliver the prototype by Friday.\n", encoding="utf-8")
    (work / "sheet.csv").write_text("Project,Owner,Status\nOrchid,Jo,Approved\n", encoding="utf-8")
    doc = Document()
    doc.add_heading("Harbor maintenance agreement", 0)
    doc.add_paragraph("The maintenance contract covers the marina through December 2026.")
    doc.save(work / "untitled.docx")
    deck = Presentation()
    slide = deck.slides.add_slide(deck.slide_layouts[0])
    slide.shapes.title.text = "Greenhouse expansion"
    slide.placeholders[1].text = "Workshop design proposal"
    deck.save(work / "slides.pptx")
    with zipfile.ZipFile(work / "project.zip", "x", zipfile.ZIP_DEFLATED) as archive:
        archive.write(work / "sheet.csv", "reports/owners.csv")
    pictures(data / "Pictures")
    media(data / "Recordings")
    cleanup = data / "Cleanup"
    for name in ["original.txt", "copy (1).txt", "copy (2).txt"]:
        (cleanup / name).write_text("Identical disposable test document.\n", encoding="utf-8")
    old = cleanup / "old-records.csv"
    old.write_bytes(b"test,amount\n" + b"placeholder,100\n" * 70000)
    ts = time.time() - 150 * 86400
    os.utime(old, (ts, ts))
    tricky = data / "Tricky"
    (tricky / "unfinished.part").write_text("Still downloading")
    (tricky / "empty.txt").touch()
    (tricky / "broken.pdf").write_bytes(b"%PDF-1.4\ntruncated example")
    (tricky / "same title.txt").write_text("First short note")
    (tricky / "same-title.txt").write_text("Second short note")
    (root / "START HERE.txt").write_text("""FilesMate test kit - synthetic files only
Use Samples as your test folder. For a fresh copy run the generator with a new path.
1. Smart Rename: scan Samples with subfolders. Compare both screenshots and the camera photo.
   Preview both Tricky notes with the same name template. Check distinct names. Skip unfinished.part.
2. Approve one change. Use Undo Ledger to restore it. Try Safety Inspector on Samples.
3. File Search: index Samples. Search Juniper, marina and greenhouse. Ask when Juniper launches
   with Qwen enabled (Thursday at 10 AM). Try summarizing the notes.
4. Insights: filter to Bills, March 2026. Expect USD 1511.50, EUR 18.50, INR 123456.78.
   Save the CSV and tax ZIP in Exports, outside Samples.
5. Clean Up: scan Samples, age 90 days, size 1 MiB. Look for three identical text files,
   two similar sailboat images and old-records.csv. Keep one original. Undo duplicate moves.
6. Ask FilesMate: split Work/bundle.pdf after page 2. Check both parts and undo.
7. Enable RapidOCR and reindex for scanned receipts. With SmolVLM inspect scan_9001.png.
   With English transcription enabled, reindex Recordings and search for lighthouse.
8. Settings: watch Inbox in Review only. Copy in a sample, check Queue, reject it, then
   test pause/resume. Remove the watch when finished. Try a rule for PDF files in Bills.
9. Tricky includes a deliberately incomplete PDF. Other healthy files should still work.
""", encoding="utf-8")
    hashes = {p.relative_to(data).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
              for p in sorted(data.rglob("*")) if p.is_file()}
    (root / "originals.json").write_text(json.dumps(hashes, indent=2), encoding="utf-8")
    print(f"Created {len(hashes)} samples in {data}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", nargs="?", type=Path, default=Path.home() / "Downloads/FilesMate Demo")
    build(parser.parse_args().destination.resolve())
