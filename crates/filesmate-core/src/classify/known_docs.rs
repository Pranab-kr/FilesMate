use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::OnceLock;

use chrono::{Datelike, Duration, NaiveDate, Utc};
use regex::Regex;

use crate::domain::{
    CategoryScore, EvidenceItem, EvidenceSource, ExtractedFieldSummary, FileCategory,
};
use crate::extract::protocol::ExtractionResult;
use crate::safety::extract_locked_extension;

/// Single extracted field carrying explicit provenance for `DecisionTrace` ("Why This Name?").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMatch {
    pub value: String,
    pub raw_match: String,
    pub source: EvidenceSource,
    pub detail: String,
}

/// Structured fields extracted deterministically by `KnownDocuments` + metadata heuristics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownDocFields {
    pub document_date: Option<FieldMatch>,
    pub capture_time: Option<FieldMatch>,
    pub vendor_or_sender: Option<FieldMatch>,
    pub reference_id: Option<FieldMatch>,
    pub amount_currency: Option<FieldMatch>,
    pub currency_code: Option<String>,
    pub subject: Option<FieldMatch>,
    pub camera: Option<FieldMatch>,
    pub origin_host: Option<FieldMatch>,
}

impl KnownDocFields {
    pub fn to_summary(&self) -> ExtractedFieldSummary {
        ExtractedFieldSummary {
            vendor_or_sender: self.vendor_or_sender.as_ref().map(|f| f.value.clone()),
            document_date: self.document_date.as_ref().map(|f| f.value.clone()),
            reference_id: self.reference_id.as_ref().map(|f| f.value.clone()),
            amount_currency: self.amount_currency.as_ref().map(|f| f.value.clone()),
        }
    }
}

/// Output of deterministic `KnownDocuments` & metadata/extension analysis (prior to rules/habits).
#[derive(Debug, Clone)]
pub struct KnownDocAnalysis {
    pub category: FileCategory,
    pub confidence: f32,
    pub category_candidates: Vec<CategoryScore>,
    pub evidence: Vec<EvidenceItem>,
    pub fields: KnownDocFields,
    pub validation_warnings: Vec<String>,
    pub is_strong_signature: bool,
}

/// Input snapshot passed into deterministic classification & rule matching.
#[derive(Debug, Clone)]
pub struct ClassificationInput<'a> {
    pub path: &'a Path,
    pub relative_path: Option<&'a str>,
    pub filename: &'a str,
    pub extension: Option<String>,
    pub file_size: u64,
    pub mtime_ns: Option<i64>,
    pub extraction: &'a ExtractionResult,
}

impl<'a> ClassificationInput<'a> {
    pub fn from_extraction(
        path: &'a Path,
        relative_path: Option<&'a str>,
        file_size: u64,
        mtime_ns: Option<i64>,
        extraction: &'a ExtractionResult,
    ) -> Self {
        let filename = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let extension = extract_locked_extension(filename)
            .map(|e| e.trim_start_matches('.').to_ascii_lowercase());
        Self {
            path,
            relative_path,
            filename,
            extension,
            file_size,
            mtime_ns,
            extraction,
        }
    }

    pub fn metadata_value(&self, key: &str) -> Option<&str> {
        self.extraction
            .metadata
            .get(key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    }
}

/// Run `KnownDocuments` regex/structural classification and structured field extraction.
pub fn analyze_known_document(input: &ClassificationInput<'_>) -> KnownDocAnalysis {
    let text = input.extraction.text.as_str();
    let text_lower = text.to_ascii_lowercase();
    let filename_lower = input.filename.to_ascii_lowercase();
    let ext = input.extension.as_deref().unwrap_or("");

    let mut scores: HashMap<FileCategory, f32> = HashMap::new();
    let mut evidence: Vec<EvidenceItem> = Vec::new();
    let mut validation_warnings: Vec<String> = Vec::new();

    if input.extraction.mime_ext_mismatch {
        validation_warnings.push(
            "Detected file content MIME type does not match its filename extension".to_string(),
        );
    }

    let mut add_score =
        |cat: FileCategory, delta: f32, source: EvidenceSource, label: &str, detail: String| {
            let entry = scores.entry(cat).or_insert(0.0);
            *entry = (*entry + delta).min(1.0);
            evidence.push(EvidenceItem {
                source,
                label: label.to_string(),
                detail,
                weight: delta,
            });
        };

    // 1. Structured fields extraction first (many fields strengthen classification too).
    let origin_host = extract_origin_host(&input.extraction.metadata);
    let reference_id = extract_reference_id(input.filename, text);
    let (amount_currency, currency_code) = extract_amount_currency(text);
    let camera = extract_camera_label(&input.extraction.metadata);

    // 2. Download origin host signals.
    if let Some(origin) = &origin_host {
        let host = origin.value.to_ascii_lowercase();
        if host.contains("stripe.com")
            || host.contains("paddle.com")
            || host.contains("billing.")
            || host.contains("invoices.")
        {
            add_score(
                FileCategory::Invoice,
                0.35,
                EvidenceSource::DownloadOrigin,
                "Billing origin host",
                format!("Downloaded from {}", origin.value),
            );
        } else if host.contains("irs.gov")
            || host.contains("hmrc.gov.uk")
            || host.contains("incometax.gov")
        {
            add_score(
                FileCategory::TaxDocument,
                0.45,
                EvidenceSource::DownloadOrigin,
                "Tax authority origin host",
                format!("Downloaded from {}", origin.value),
            );
        } else if host.contains("github.com") || host.contains("gitlab.com") {
            if is_installer_ext(ext) {
                add_score(
                    FileCategory::Installer,
                    0.25,
                    EvidenceSource::DownloadOrigin,
                    "Release origin host",
                    format!("Installer downloaded from {}", origin.value),
                );
            } else if is_code_ext(ext) {
                add_score(
                    FileCategory::Code,
                    0.25,
                    EvidenceSource::DownloadOrigin,
                    "Repository origin host",
                    format!("Source downloaded from {}", origin.value),
                );
            }
        }
    }

    // 3. Extension / container baseline signals.
    score_by_extension(ext, &filename_lower, &mut add_score);

    // 4. Image EXIF / screenshot / photo / graphic signals.
    if is_image_ext(ext) {
        score_image_signals(
            ext,
            &filename_lower,
            &input.extraction.metadata,
            camera.as_ref(),
            &mut add_score,
        );
    }

    // 5. KnownDocuments textual & filename structural detectors.
    let mut strong_doc_hits: u32 = 0;

    // 5a. ID Documents (highest sensitivity)
    let id_hits = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "passport",
            "driver license",
            "driver's license",
            "driving licence",
            "national id",
            "identity card",
            "date of birth",
            "nationality",
        ],
    );
    let has_mrz = mrz_regex().is_match(text);
    if has_mrz || id_hits >= 2 || (id_hits == 1 && filename_lower.contains("passport")) {
        let delta = if has_mrz {
            0.85
        } else {
            0.50 + (id_hits as f32 * 0.12).min(0.30)
        };
        add_score(
            FileCategory::IdDocument,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "ID document pattern",
            if has_mrz {
                "Matched ICAO MRZ passport line".to_string()
            } else {
                format!("Matched {id_hits} identity document markers")
            },
        );
        strong_doc_hits += 1;
    }

    // 5b. Tax Documents (sensitive)
    let tax_hits = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "form w-2",
            "w-2",
            "form 1099",
            "1099-nec",
            "1099-misc",
            "form 1040",
            "form 16",
            "p60",
            "tax return",
            "assessment notice",
            "income tax",
            "tax summary",
            "internal revenue service",
            "hmrc",
            "tax year",
        ],
    );
    if tax_hits >= 1 {
        let delta = (0.45 + (tax_hits as f32 * 0.14)).min(0.86);
        add_score(
            FileCategory::TaxDocument,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "Tax document markers",
            format!("Matched {tax_hits} tax filing indicators"),
        );
        if tax_hits >= 2 {
            strong_doc_hits += 1;
        }
    }

    // 5c. Bank Statements (sensitive)
    let bank_hits = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "bank statement",
            "monthly statement",
            "statement period",
            "opening balance",
            "closing balance",
            "account summary",
            "beginning balance",
            "ending balance",
            "routing number",
            "swift",
            "iban",
        ],
    );
    let has_iban = iban_regex().is_match(text);
    if bank_hits >= 2 || has_iban || (bank_hits == 1 && filename_lower.contains("statement")) {
        let delta =
            (0.42 + (bank_hits as f32 * 0.13) + if has_iban { 0.25 } else { 0.0 }).min(0.88);
        add_score(
            FileCategory::BankStatement,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "Bank statement markers",
            if has_iban {
                format!("Matched IBAN + {bank_hits} bank statement markers")
            } else {
                format!("Matched {bank_hits} bank statement markers")
            },
        );
        if bank_hits >= 2 || has_iban {
            strong_doc_hits += 1;
        }
    }

    // 5d. Invoices (multilingual)
    let invoice_hits = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "tax invoice",
            "invoice",
            "facture",
            "rechnung",
            "factura",
            "bill to",
            "amount due",
            "balance due",
            "invoice number",
            "invoice no",
            "invoice date",
            "subtotal",
            "vat",
            "gst",
        ],
    );
    let has_inv_ref = reference_id
        .as_ref()
        .is_some_and(|r| r.value.to_ascii_uppercase().starts_with("INV"));
    if invoice_hits >= 1 || has_inv_ref {
        let mut delta = (0.34 + (invoice_hits as f32 * 0.13)).min(0.76);
        if has_inv_ref {
            delta = (delta + 0.18).min(0.88);
        }
        if amount_currency.is_some() {
            delta = (delta + 0.08).min(0.90);
        }
        add_score(
            FileCategory::Invoice,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "Invoice markers",
            format!(
                "Matched {invoice_hits} invoice keywords{}",
                if has_inv_ref { " + INV reference" } else { "" }
            ),
        );
        if invoice_hits >= 2 || (invoice_hits >= 1 && (has_inv_ref || amount_currency.is_some())) {
            strong_doc_hits += 1;
        }
    }

    // 5e. Receipts
    let receipt_hits = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "payment receipt",
            "receipt",
            "order confirmation",
            "paid via",
            "total paid",
            "payment received",
            "thank you for your purchase",
            "thank you for your order",
            "pos terminal",
            "cashier",
            "transaction id",
        ],
    );
    let has_rec_ref = reference_id
        .as_ref()
        .is_some_and(|r| r.value.to_ascii_uppercase().starts_with("REC"));
    if receipt_hits >= 1 || has_rec_ref {
        let mut delta = (0.36 + (receipt_hits as f32 * 0.14)).min(0.78);
        if has_rec_ref {
            delta = (delta + 0.16).min(0.88);
        }
        if amount_currency.is_some() {
            delta = (delta + 0.08).min(0.89);
        }
        add_score(
            FileCategory::Receipt,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "Receipt markers",
            format!("Matched {receipt_hits} receipt/payment keywords"),
        );
        if receipt_hits >= 2 || (receipt_hits >= 1 && amount_currency.is_some()) {
            strong_doc_hits += 1;
        }
    }

    // 5f. Tickets & Boarding Passes
    let ticket_hits = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "boarding pass",
            "e-ticket",
            "eticket",
            "pnr",
            "booking reference",
            "flight",
            "departure",
            "gate",
            "seat",
            "itinerary",
            "airline",
        ],
    );
    if ticket_hits >= 2 || (ticket_hits >= 1 && filename_lower.contains("ticket")) {
        let delta = (0.38 + (ticket_hits as f32 * 0.12)).min(0.88);
        add_score(
            FileCategory::Ticket,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "Ticket / boarding pass markers",
            format!("Matched {ticket_hits} travel ticket indicators"),
        );
        if ticket_hits >= 3 {
            strong_doc_hits += 1;
        }
    }

    // 5g. Contracts & Legal Agreements (sensitive)
    let contract_hits = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "whereas",
            "hereby agrees",
            "non-disclosure",
            "confidentiality agreement",
            "governing law",
            "in witness whereof",
            "master services agreement",
            "employment agreement",
            "lease agreement",
            "contract",
            "nda",
            "indemnification",
        ],
    );
    if contract_hits >= 2 || (contract_hits >= 1 && filename_lower.contains("contract")) {
        let delta = (0.38 + (contract_hits as f32 * 0.13)).min(0.86);
        add_score(
            FileCategory::Contract,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "Contract / legal clause markers",
            format!("Matched {contract_hits} contract indicators"),
        );
        if contract_hits >= 3 {
            strong_doc_hits += 1;
        }
    }

    // 5h. Resumes / CVs
    let resume_sections = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "curriculum vitae",
            "resume",
            "work experience",
            "professional experience",
            "education",
            "skills",
            "certifications",
            "references available",
        ],
    );
    if resume_sections >= 3
        || filename_lower.contains("resume")
        || filename_lower.contains("_cv")
        || filename_lower.starts_with("cv_")
        || filename_lower.starts_with("cv-")
    {
        let delta = (0.42 + (resume_sections as f32 * 0.12)).min(0.86);
        add_score(
            FileCategory::Resume,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "Resume / CV markers",
            format!("Matched {resume_sections} resume section markers"),
        );
        if resume_sections >= 3 {
            strong_doc_hits += 1;
        }
    }

    // 5i. Study Material
    let study_hits = count_keyword_hits(
        &text_lower,
        &filename_lower,
        &[
            "study guide",
            "lecture notes",
            "lecture",
            "syllabus",
            "homework",
            "assignment",
            "midterm",
            "final exam",
            "course:",
            "university",
            "textbook",
            "chapter ",
        ],
    );
    if study_hits >= 2 || (study_hits >= 1 && filename_lower.contains("study")) {
        let delta = (0.36 + (study_hits as f32 * 0.12)).min(0.82);
        add_score(
            FileCategory::StudyMaterial,
            delta,
            EvidenceSource::KnownDocumentPattern,
            "Study material markers",
            format!("Matched {study_hits} academic/study markers"),
        );
    }

    // 5j. Ebook content cue in PDFs
    if ext == "pdf"
        && text_lower.contains("isbn")
        && (text_lower.contains("table of contents") || text_lower.contains("chapter 1"))
    {
        add_score(
            FileCategory::Ebook,
            0.70,
            EvidenceSource::KnownDocumentPattern,
            "Ebook ISBN + chapters",
            "Matched ISBN and chapter/table-of-contents structure".to_string(),
        );
    }

    // 6. Pick top category & build sorted candidates.
    if scores.is_empty() {
        scores.insert(FileCategory::Other, 0.30);
        evidence.push(EvidenceItem {
            source: EvidenceSource::FileMetadata,
            label: "Fallback category".to_string(),
            detail: "No known document pattern or recognized extension matched".to_string(),
            weight: 0.30,
        });
    }

    let mut candidates: Vec<CategoryScore> = scores
        .into_iter()
        .map(|(category, score)| CategoryScore { category, score })
        .collect();
    candidates.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.category.as_db_str().cmp(b.category.as_db_str()))
    });

    let selected_category = candidates[0].category;
    let image = matches!(
        selected_category,
        FileCategory::Screenshot | FileCategory::Photo | FileCategory::Graphic
    );
    // A date visible inside a screenshot isn't the date it was taken.
    let document_date = extract_document_date(
        input.filename,
        if image { "" } else { text },
        &input.extraction.metadata,
    );
    let capture_time = if image {
        document_date
            .as_ref()
            .and_then(|date| capture_clock(input, &date.value))
    } else {
        None
    };
    let raw_top = candidates[0].score;
    let second_score = candidates.get(1).map(|c| c.score).unwrap_or(0.0);

    // Extract vendor & subject now that we know the likely category.
    let vendor_or_sender = extract_vendor_or_sender(
        input.filename,
        text,
        origin_host.as_ref(),
        selected_category,
    );
    let subject = if image {
        image_subject(input, selected_category, camera.as_ref())
    } else {
        extract_subject(
            input.filename,
            text,
            &input.extraction.metadata,
            vendor_or_sender.as_ref().map(|v| v.value.as_str()),
            selected_category,
        )
    };

    // Deterministic confidence adjustment (AI_PIPELINE.md §3.5: degraded/no-ONNX safety discipline).
    let mut confidence = raw_top;
    if second_score > 0.35 && (raw_top - second_score) < 0.15 {
        confidence = (confidence - 0.12).max(0.25);
        validation_warnings.push(format!(
            "Close category competition between {:?} ({:.2}) and {:?} ({:.2})",
            selected_category, raw_top, candidates[1].category, second_score
        ));
    }
    if input.extraction.mime_ext_mismatch {
        confidence = (confidence - 0.20).max(0.20);
    }

    let is_strong_signature = strong_doc_hits > 0
        || matches!(
            selected_category,
            FileCategory::Installer
                | FileCategory::Archive
                | FileCategory::Audio
                | FileCategory::Video
                | FileCategory::Spreadsheet
                | FileCategory::Presentation
                | FileCategory::Ebook
        )
        || (selected_category == FileCategory::Photo && camera.is_some())
        || (selected_category == FileCategory::Screenshot
            && input
                .metadata_value("software")
                .is_some_and(is_screenshot_software));

    // Per AI_PIPELINE.md §3.5: without Tier-1 ONNX calibrator, cap non-signature deterministic
    // items at <= 0.78 so ambiguous files route conservatively to HoldForReview.
    if !is_strong_signature {
        confidence = confidence.min(0.78);
    } else if selected_category.is_sensitive() {
        // Sensitive categories require >= 0.92 for AutoApply; deterministic layer caps them <= 0.88
        // so sensitive files without an explicit user rule ALWAYS route to HoldForReview.
        confidence = confidence.min(0.88);
    } else {
        confidence = confidence.clamp(0.10, 0.90);
    }

    let fields = KnownDocFields {
        document_date,
        capture_time,
        vendor_or_sender,
        reference_id,
        amount_currency,
        currency_code,
        subject,
        camera,
        origin_host,
    };

    KnownDocAnalysis {
        category: selected_category,
        confidence,
        category_candidates: candidates,
        evidence,
        fields,
        validation_warnings,
        is_strong_signature,
    }
}

fn score_by_extension(
    ext: &str,
    filename_lower: &str,
    add_score: &mut impl FnMut(FileCategory, f32, EvidenceSource, &str, String),
) {
    match ext {
        "xlsx" | "xls" | "ods" | "csv" | "tsv" | "numbers" => {
            add_score(
                FileCategory::Spreadsheet,
                0.76,
                EvidenceSource::FileMetadata,
                "Spreadsheet extension",
                format!("File extension .{ext}"),
            );
        }
        "pptx" | "ppt" | "odp" | "key" => {
            add_score(
                FileCategory::Presentation,
                0.78,
                EvidenceSource::FileMetadata,
                "Presentation extension",
                format!("File extension .{ext}"),
            );
        }
        "epub" | "mobi" | "azw3" | "fb2" | "djvu" => {
            add_score(
                FileCategory::Ebook,
                0.82,
                EvidenceSource::FileMetadata,
                "Ebook extension",
                format!("File extension .{ext}"),
            );
        }
        "exe" | "msi" | "msix" | "msixbundle" | "deb" | "rpm" | "appimage" | "flatpakref"
        | "pkg" | "dmg" => {
            let bonus = if filename_lower.contains("setup")
                || filename_lower.contains("install")
                || filename_lower.contains("update")
            {
                0.88
            } else {
                0.80
            };
            add_score(
                FileCategory::Installer,
                bonus,
                EvidenceSource::KnownDocumentPattern,
                "Installer package pattern",
                format!("Installer extension .{ext}"),
            );
        }
        "zip" | "tar" | "tar.gz" | "tgz" | "tar.xz" | "tar.zst" | "tar.bz2" | "7z" | "rar"
        | "gz" | "bz2" | "xz" => {
            add_score(
                FileCategory::Archive,
                0.80,
                EvidenceSource::FileMetadata,
                "Archive extension",
                format!("Archive extension .{ext}"),
            );
        }
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "opus" | "aac" | "wma" => {
            add_score(
                FileCategory::Audio,
                0.84,
                EvidenceSource::FileMetadata,
                "Audio extension",
                format!("Audio extension .{ext}"),
            );
        }
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "m4v" => {
            add_score(
                FileCategory::Video,
                0.84,
                EvidenceSource::FileMetadata,
                "Video extension",
                format!("Video extension .{ext}"),
            );
        }
        "svg" | "ai" | "psd" | "fig" | "eps" | "xcf" | "ico" => {
            add_score(
                FileCategory::Graphic,
                0.80,
                EvidenceSource::FileMetadata,
                "Vector/graphic extension",
                format!("Graphic extension .{ext}"),
            );
        }
        "rs" | "py" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "go" | "java" | "c" | "cpp"
        | "h" | "hpp" | "cs" | "rb" | "php" | "sh" | "ps1" | "sql" | "html" | "css" | "toml"
        | "yaml" | "yml" | "json" | "xml" => {
            add_score(
                FileCategory::Code,
                0.74,
                EvidenceSource::FileMetadata,
                "Source/config code extension",
                format!("Code extension .{ext}"),
            );
        }
        "pdf" | "docx" | "doc" | "odt" | "rtf" | "txt" | "md" | "markdown" => {
            add_score(
                FileCategory::Document,
                0.35,
                EvidenceSource::FileMetadata,
                "General document extension",
                format!("Document extension .{ext}"),
            );
        }
        _ => {}
    }
}

fn score_image_signals(
    ext: &str,
    filename_lower: &str,
    metadata: &BTreeMap<String, String>,
    camera: Option<&FieldMatch>,
    add_score: &mut impl FnMut(FileCategory, f32, EvidenceSource, &str, String),
) {
    let software = metadata
        .get("software")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let is_screenshot_name = filename_lower.starts_with("screenshot")
        || filename_lower.starts_with("screen shot")
        || filename_lower.starts_with("screen_shot")
        || filename_lower.starts_with("capture")
        || filename_lower.starts_with("snip")
        || filename_lower.contains("screenshot");

    if let Some(sw) = software
        && is_screenshot_software(sw)
    {
        add_score(
            FileCategory::Screenshot,
            0.86,
            EvidenceSource::FileMetadata,
            "Screenshot EXIF software",
            format!("Image metadata software = '{sw}'"),
        );
        return;
    }

    if is_screenshot_name {
        add_score(
            FileCategory::Screenshot,
            0.78,
            EvidenceSource::KnownDocumentPattern,
            "Screenshot filename pattern",
            "Filename matches screenshot naming convention".to_string(),
        );
    }

    if let Some(cam) = camera {
        add_score(
            FileCategory::Photo,
            0.86,
            EvidenceSource::FileMetadata,
            "Camera EXIF metadata",
            format!("EXIF camera: {}", cam.raw_match),
        );
        return;
    }

    let is_camera_name = filename_lower.starts_with("img_")
        || filename_lower.starts_with("dsc_")
        || filename_lower.starts_with("dscn")
        || filename_lower.starts_with("pxl_")
        || filename_lower.starts_with("mvimg_")
        || filename_lower.starts_with("dcim");

    if is_camera_name {
        add_score(
            FileCategory::Photo,
            0.74,
            EvidenceSource::KnownDocumentPattern,
            "Camera filename pattern",
            "Filename matches standard camera DCIM/IMG/PXL prefix".to_string(),
        );
    } else if filename_lower.contains("logo")
        || filename_lower.contains("icon")
        || filename_lower.contains("banner")
        || filename_lower.contains("mockup")
        || filename_lower.contains("diagram")
    {
        add_score(
            FileCategory::Graphic,
            0.72,
            EvidenceSource::KnownDocumentPattern,
            "Graphic filename cue",
            "Filename matches graphic/design asset cue".to_string(),
        );
    } else if matches!(
        ext,
        "jpg" | "jpeg" | "heic" | "heif" | "cr2" | "nef" | "arw" | "dng"
    ) {
        add_score(
            FileCategory::Photo,
            0.58,
            EvidenceSource::FileMetadata,
            "Photographic image extension",
            format!("Photographic extension .{ext}"),
        );
    } else if !is_screenshot_name {
        add_score(
            FileCategory::Graphic,
            0.48,
            EvidenceSource::FileMetadata,
            "Raster image extension",
            format!("Image extension .{ext}"),
        );
    }
}

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "heic"
            | "heif"
            | "bmp"
            | "tiff"
            | "tif"
            | "gif"
            | "cr2"
            | "nef"
            | "arw"
            | "dng"
    )
}

fn is_installer_ext(ext: &str) -> bool {
    matches!(
        ext,
        "exe"
            | "msi"
            | "msix"
            | "msixbundle"
            | "deb"
            | "rpm"
            | "appimage"
            | "flatpakref"
            | "pkg"
            | "dmg"
    )
}

fn is_code_ext(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "py"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "go"
            | "java"
            | "c"
            | "cpp"
            | "cs"
            | "rb"
            | "php"
            | "sh"
            | "ps1"
            | "sql"
            | "toml"
            | "yaml"
            | "yml"
            | "json"
            | "xml"
    )
}

pub fn is_screenshot_software(sw: &str) -> bool {
    let lower = sw.to_ascii_lowercase();
    [
        "snipping tool",
        "sharex",
        "flameshot",
        "spectacle",
        "gnome screenshot",
        "gnome-screenshot",
        "screenclip",
        "greenshot",
        "lightshot",
        "cleanshot",
        "screenshot",
        "xfce4-screenshooter",
        "grim",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn count_keyword_hits(text_lower: &str, filename_lower: &str, keywords: &[&str]) -> usize {
    keywords
        .iter()
        .filter(|kw| text_lower.contains(**kw) || filename_lower.contains(**kw))
        .count()
}

fn extract_origin_host(metadata: &BTreeMap<String, String>) -> Option<FieldMatch> {
    let raw = metadata.get("origin_host")?.trim();
    if raw.is_empty() {
        return None;
    }
    let normalized = raw
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or(raw)
        .trim()
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    Some(FieldMatch {
        value: normalized,
        raw_match: raw.to_string(),
        source: EvidenceSource::DownloadOrigin,
        detail: "Download origin host metadata".to_string(),
    })
}

fn extract_camera_label(metadata: &BTreeMap<String, String>) -> Option<FieldMatch> {
    let make = metadata
        .get("make")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let model = metadata
        .get("model")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    match (make, model) {
        (Some(mk), Some(md)) => {
            let value = if md
                .to_ascii_lowercase()
                .starts_with(&mk.to_ascii_lowercase())
            {
                md.to_string()
            } else {
                format!("{mk} {md}")
            };
            Some(FieldMatch {
                raw_match: value.clone(),
                value,
                source: EvidenceSource::FileMetadata,
                detail: "EXIF camera make/model".to_string(),
            })
        }
        (Some(mk), None) => Some(FieldMatch {
            value: mk.to_string(),
            raw_match: mk.to_string(),
            source: EvidenceSource::FileMetadata,
            detail: "EXIF camera make".to_string(),
        }),
        (None, Some(md)) => Some(FieldMatch {
            value: md.to_string(),
            raw_match: md.to_string(),
            source: EvidenceSource::FileMetadata,
            detail: "EXIF camera model".to_string(),
        }),
        (None, None) => None,
    }
}

/// Validate a candidate calendar date against `1990-01-01..=today+365d` (`AI_PIPELINE.md` §3.2).
pub fn is_valid_document_date(date: NaiveDate) -> bool {
    let min_date = NaiveDate::from_ymd_opt(1990, 1, 1).expect("1990-01-01 valid");
    let max_date = Utc::now().date_naive() + Duration::days(365);
    date >= min_date && date <= max_date
}

fn capture_clock(input: &ClassificationInput<'_>, date: &str) -> Option<FieldMatch> {
    static STAMP: OnceLock<Regex> = OnceLock::new();
    let re = STAMP.get_or_init(|| Regex::new(
        r"(?:^|[^0-9])([0-9]{4})[-_:]?([0-9]{2})[-_:]?([0-9]{2})[T _-]+([0-9]{2})[:.-]?([0-9]{2})[:.-]?([0-9]{2})(?:$|[^0-9])"
    ).unwrap());
    [
        input.metadata_value("datetime_original"),
        Some(input.filename),
    ]
    .into_iter()
    .flatten()
    .find_map(|raw| {
        let c = re.captures(raw)?;
        if format!("{}-{}-{}", &c[1], &c[2], &c[3]) != date {
            return None;
        }
        let time = chrono::NaiveTime::from_hms_opt(
            c[4].parse().ok()?,
            c[5].parse().ok()?,
            c[6].parse().ok()?,
        )?;
        Some(FieldMatch {
            value: time.format("%H-%M-%S").to_string(),
            raw_match: raw.to_owned(),
            source: EvidenceSource::FileMetadata,
            detail: "Capture time from EXIF or the original filename".into(),
        })
    })
}

fn image_subject(
    input: &ClassificationInput<'_>,
    category: FileCategory,
    camera: Option<&FieldMatch>,
) -> Option<FieldMatch> {
    // Only suggest short headings, never arbitrary OCR paragraphs, account
    // numbers, email addresses or verification codes.
    if category == FileCategory::Screenshot
        && input
            .metadata_value("ocr_confidence")
            .and_then(|v| v.parse::<f32>().ok())
            .is_some_and(|v| v >= 0.85)
        && let Some(line) = input
            .extraction
            .text
            .lines()
            .map(str::trim)
            .find(|s| !s.is_empty())
        && (5..=48).contains(&line.chars().count())
        && (2..=6).contains(&line.split_whitespace().count())
        && line
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, ' ' | '-' | '&'))
        && !is_generic_header(line)
        && ![
            "password",
            "passcode",
            "secret",
            "verification",
            "otp",
            "private",
            "token",
            "security code",
            "recovery",
            "sign in",
            "log in",
        ]
        .iter()
        .any(|s| line.to_ascii_lowercase().contains(s))
    {
        return Some(FieldMatch {
            value: clean_subject(line),
            raw_match: line.to_owned(),
            source: EvidenceSource::OcrText,
            detail: "High-confidence screenshot heading".into(),
        });
    }
    let stem = strip_filename_ext(input.filename);
    let separator = |c: char| !c.is_alphanumeric();
    let words = stem
        .split(separator)
        .filter(|s| {
            let lower = s.to_ascii_lowercase();
            s.chars().count() >= 2
                && s.chars().all(char::is_alphabetic)
                && !is_filename_noise(&lower)
                && !matches!(
                    lower.as_str(),
                    "photo" | "image" | "graphic" | "png" | "jpg"
                )
                && !camera.is_some_and(|c| {
                    c.value
                        .split(separator)
                        .any(|word| word.eq_ignore_ascii_case(s))
                })
                && !(s.len() >= 10
                    && s.chars().filter(char::is_ascii_uppercase).count() >= 3
                    && s.chars().any(|c| c.is_ascii_lowercase()))
        })
        .take(5)
        .map(title_case_token)
        .collect::<Vec<_>>();
    let value = if !words.is_empty() {
        words.join(" ")
    } else if camera.is_none() && category != FileCategory::Screenshot {
        let image = input.extraction.image.as_ref()?;
        format!("{}x{}", image.width, image.height)
    } else {
        return None;
    };
    Some(FieldMatch {
        raw_match: value.clone(),
        value,
        source: EvidenceSource::FileMetadata,
        detail: "Image filename or pixel dimensions".into(),
    })
}

fn extract_document_date(
    filename: &str,
    text: &str,
    metadata: &BTreeMap<String, String>,
) -> Option<FieldMatch> {
    // A labeled document date takes precedence over a PDF or Office creation timestamp.
    if let Some(caps) = labeled_date_regex().captures(text)
        && let Some(raw_val) = caps.get(1)
        && let Some(date) = parse_flexible_date(raw_val.as_str())
        && is_valid_document_date(date)
    {
        return Some(FieldMatch {
            value: date.format("%Y-%m-%d").to_string(),
            raw_match: caps[0].trim().to_string(),
            source: EvidenceSource::KnownDocumentPattern,
            detail: "Labeled document date in extracted text".to_string(),
        });
    }

    // The worker normalizes EXIF dates to ISO 8601 before sending them.
    if let Some(raw_exif) = metadata.get("datetime_original")
        && let Some(date) = parse_exif_or_iso_date(raw_exif)
        && is_valid_document_date(date)
    {
        return Some(FieldMatch {
            value: date.format("%Y-%m-%d").to_string(),
            raw_match: raw_exif.trim().to_string(),
            source: EvidenceSource::FileMetadata,
            detail: "Original date from file metadata".to_string(),
        });
    }

    // 3. Unlabeled ISO or written-month date in extracted text
    if let Some((date, raw)) = find_first_date_in_text(text) {
        return Some(FieldMatch {
            value: date.format("%Y-%m-%d").to_string(),
            raw_match: raw,
            source: EvidenceSource::KnownDocumentPattern,
            detail: "Date matched in extracted text".to_string(),
        });
    }

    // 4. Date in filename (YYYY-MM-DD, YYYY_MM_DD, YYYYMMDD)
    if let Some((date, raw)) = find_date_in_filename(filename) {
        return Some(FieldMatch {
            value: date.format("%Y-%m-%d").to_string(),
            raw_match: raw,
            source: EvidenceSource::FileMetadata,
            detail: "Date parsed from original filename".to_string(),
        });
    }

    None
}

fn parse_exif_or_iso_date(raw: &str) -> Option<NaiveDate> {
    let caps = exif_date_regex().captures(raw)?;
    let y: i32 = caps[1].parse().ok()?;
    let m: u32 = caps[2].parse().ok()?;
    let d: u32 = caps[3].parse().ok()?;
    NaiveDate::from_ymd_opt(y, m, d)
}

fn parse_flexible_date(raw: &str) -> Option<NaiveDate> {
    let trimmed = raw.trim().trim_end_matches([',', '.', ';']);
    if let Some(date) = parse_exif_or_iso_date(trimmed) {
        return Some(date);
    }
    if let Some(caps) = month_first_date_regex().captures(trimmed) {
        let month = parse_month_name(&caps[1])?;
        let day: u32 = caps[2].parse().ok()?;
        let year: i32 = caps[3].parse().ok()?;
        return NaiveDate::from_ymd_opt(year, month, day);
    }
    if let Some(caps) = day_first_date_regex().captures(trimmed) {
        let day: u32 = caps[1].parse().ok()?;
        let month = parse_month_name(&caps[2])?;
        let year: i32 = caps[3].parse().ok()?;
        return NaiveDate::from_ymd_opt(year, month, day);
    }
    if let Some(caps) = slash_dmy_mdy_regex().captures(trimmed) {
        let a: u32 = caps[1].parse().ok()?;
        let b: u32 = caps[2].parse().ok()?;
        let year: i32 = caps[3].parse().ok()?;
        if a > 12 {
            return NaiveDate::from_ymd_opt(year, b, a);
        }
        if b > 12 {
            return NaiveDate::from_ymd_opt(year, a, b);
        }
        return NaiveDate::from_ymd_opt(year, a, b).or_else(|| NaiveDate::from_ymd_opt(year, b, a));
    }
    None
}

fn find_first_date_in_text(text: &str) -> Option<(NaiveDate, String)> {
    for m in iso_date_regex().captures_iter(text) {
        if let (Ok(y), Ok(mo), Ok(d)) = (m[1].parse(), m[2].parse(), m[3].parse())
            && let Some(date) = NaiveDate::from_ymd_opt(y, mo, d)
            && is_valid_document_date(date)
        {
            return Some((date, m[0].to_string()));
        }
    }
    for m in month_first_date_regex().captures_iter(text) {
        if let (Some(mo), Ok(d), Ok(y)) = (
            parse_month_name(&m[1]),
            m[2].parse::<u32>(),
            m[3].parse::<i32>(),
        ) && let Some(date) = NaiveDate::from_ymd_opt(y, mo, d)
            && is_valid_document_date(date)
        {
            return Some((date, m[0].to_string()));
        }
    }
    for m in day_first_date_regex().captures_iter(text) {
        if let (Ok(d), Some(mo), Ok(y)) = (
            m[1].parse::<u32>(),
            parse_month_name(&m[2]),
            m[3].parse::<i32>(),
        ) && let Some(date) = NaiveDate::from_ymd_opt(y, mo, d)
            && is_valid_document_date(date)
        {
            return Some((date, m[0].to_string()));
        }
    }
    None
}

fn find_date_in_filename(filename: &str) -> Option<(NaiveDate, String)> {
    for m in filename_sep_date_regex().captures_iter(filename) {
        if let (Ok(y), Ok(mo), Ok(d)) = (m[1].parse(), m[2].parse(), m[3].parse())
            && let Some(date) = NaiveDate::from_ymd_opt(y, mo, d)
            && is_valid_document_date(date)
        {
            return Some((date, m[0].to_string()));
        }
    }
    for m in filename_compact_date_regex().captures_iter(filename) {
        if let (Ok(y), Ok(mo), Ok(d)) = (m[1].parse(), m[2].parse(), m[3].parse())
            && let Some(date) = NaiveDate::from_ymd_opt(y, mo, d)
            && is_valid_document_date(date)
        {
            return Some((date, m[0].to_string()));
        }
    }
    None
}

fn parse_month_name(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn extract_reference_id(filename: &str, text: &str) -> Option<FieldMatch> {
    // 1. Explicit prefixed codes (INV-..., REC-..., ORD-..., PNR-...) in text
    if let Some(m) = prefixed_ref_regex().find(text) {
        let val = normalize_ref_token(m.as_str());
        if val.chars().any(|c| c.is_ascii_digit()) {
            return Some(FieldMatch {
                value: val,
                raw_match: m.as_str().trim().to_string(),
                source: EvidenceSource::KnownDocumentPattern,
                detail: "Reference code matched in extracted text".to_string(),
            });
        }
    }

    // 2. Labeled reference IDs in text (Invoice Number: ..., Receipt #: ..., Booking Reference: ...)
    for caps in labeled_ref_regex().captures_iter(text) {
        let candidate = normalize_ref_token(&caps[1]);
        if candidate.len() >= 3 && candidate.chars().any(|c| c.is_ascii_digit()) {
            return Some(FieldMatch {
                value: candidate,
                raw_match: caps[0].trim().to_string(),
                source: EvidenceSource::KnownDocumentPattern,
                detail: "Labeled reference identifier in extracted text".to_string(),
            });
        }
    }

    // 3. Prefixed codes in filename
    if let Some(m) = prefixed_ref_regex().find(filename) {
        let val = normalize_ref_token(m.as_str());
        if val.chars().any(|c| c.is_ascii_digit()) {
            return Some(FieldMatch {
                value: val,
                raw_match: m.as_str().trim().to_string(),
                source: EvidenceSource::FileMetadata,
                detail: "Reference code matched in filename".to_string(),
            });
        }
    }

    None
}

fn normalize_ref_token(raw: &str) -> String {
    raw.trim()
        .replace([' ', '#'], "-")
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_uppercase()
}

fn extract_amount_currency(text: &str) -> (Option<FieldMatch>, Option<String>) {
    // 1. Prefer amounts on lines with explicit total/balance labels.
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let is_total_line = lower.contains("amount due")
            || lower.contains("total due")
            || lower.contains("grand total")
            || lower.contains("total paid")
            || lower.contains("balance due")
            || lower.contains("closing balance")
            || lower.contains("net payable")
            || lower.contains("total:")
            || lower.contains("total ");
        if is_total_line
            && !lower.contains("subtotal")
            && !lower.contains("sub total")
            && let Some((fm, iso)) = parse_currency_amount_in_slice(line)
        {
            return (Some(fm), Some(iso));
        }
    }

    // 2. Fallback to first ISO-code or currency-symbol amount anywhere in text.
    if let Some((fm, iso)) = parse_currency_amount_in_slice(text) {
        return (Some(fm), Some(iso));
    }

    (None, None)
}

pub(crate) fn parse_currency_amount_in_slice(slice: &str) -> Option<(FieldMatch, String)> {
    if let Some(caps) = iso_prefix_amount_regex().captures(slice) {
        let iso = caps[1].to_ascii_uppercase();
        let num = caps[2].replace(',', "");
        if num.chars().any(|c| c.is_ascii_digit()) {
            let value = format!("{iso} {num}");
            return Some((
                FieldMatch {
                    value,
                    raw_match: caps[0].trim().to_string(),
                    source: EvidenceSource::KnownDocumentPattern,
                    detail: format!("ISO-4217 currency amount ({iso})"),
                },
                iso,
            ));
        }
    }

    if let Some(caps) = iso_suffix_amount_regex().captures(slice) {
        let num = caps[1].replace(',', "");
        let iso = caps[2].to_ascii_uppercase();
        if num.chars().any(|c| c.is_ascii_digit()) {
            let value = format!("{iso} {num}");
            return Some((
                FieldMatch {
                    value,
                    raw_match: caps[0].trim().to_string(),
                    source: EvidenceSource::KnownDocumentPattern,
                    detail: format!("ISO-4217 currency amount ({iso})"),
                },
                iso,
            ));
        }
    }

    if let Some(caps) = symbol_amount_regex().captures(slice) {
        let sym = &caps[1];
        let num = caps[2].replace(',', "");
        let iso = match sym.to_ascii_uppercase().as_str() {
            "US$" | "$" => "USD",
            "CA$" => "CAD",
            "A$" | "AU$" => "AUD",
            "S$" => "SGD",
            "€" => "EUR",
            "£" => "GBP",
            "₹" => "INR",
            "¥" => "JPY",
            _ => "USD",
        }
        .to_string();
        if num.chars().any(|c| c.is_ascii_digit()) {
            let value = format!("{iso} {num}");
            return Some((
                FieldMatch {
                    value,
                    raw_match: caps[0].trim().to_string(),
                    source: EvidenceSource::KnownDocumentPattern,
                    detail: format!("Currency symbol amount mapped to {iso}"),
                },
                iso,
            ));
        }
    }

    None
}

fn extract_vendor_or_sender(
    filename: &str,
    text: &str,
    origin_host: Option<&FieldMatch>,
    category: FileCategory,
) -> Option<FieldMatch> {
    // 1. Explicit labeled vendor/issuer line in extracted text.
    if let Some(caps) = labeled_vendor_regex().captures(text) {
        let cleaned = clean_vendor_name(&caps[1]);
        if !cleaned.is_empty() && !is_generic_header(&cleaned) {
            return Some(FieldMatch {
                value: cleaned,
                raw_match: caps[0].trim().to_string(),
                source: EvidenceSource::KnownDocumentPattern,
                detail: "Labeled vendor/sender field in document text".to_string(),
            });
        }
    }

    // 2. Download origin host mapping.
    if let Some(origin) = origin_host
        && let Some(vendor) = vendor_from_origin_host(&origin.value)
    {
        return Some(FieldMatch {
            value: vendor,
            raw_match: origin.raw_match.clone(),
            source: EvidenceSource::DownloadOrigin,
            detail: format!("Vendor inferred from download origin {}", origin.value),
        });
    }

    // 3. Top header line of structured documents (Invoices, Receipts, Statements, Tickets, Contracts).
    if matches!(
        category,
        FileCategory::Invoice
            | FileCategory::Receipt
            | FileCategory::BankStatement
            | FileCategory::TaxDocument
            | FileCategory::Ticket
            | FileCategory::Contract
    ) {
        for raw_line in text.lines().take(6) {
            let trimmed = raw_line.trim();
            if trimmed.len() < 3 || trimmed.len() > 60 {
                continue;
            }
            if trimmed.contains(':') || trimmed.starts_with('#') {
                continue;
            }
            let cleaned = clean_vendor_name(trimmed);
            if cleaned.len() >= 2
                && cleaned.chars().any(|c| c.is_ascii_alphabetic())
                && !is_generic_header(&cleaned)
                && !cleaned
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '-' || c == '/')
            {
                return Some(FieldMatch {
                    value: cleaned,
                    raw_match: trimmed.to_string(),
                    source: EvidenceSource::KnownDocumentPattern,
                    detail: "Document header organization name".to_string(),
                });
            }
        }
    }

    // Images already have dedicated subject and camera tokens. A camera
    // brand, capture utility or first word of a photo name isn't a sender.
    if matches!(
        category,
        FileCategory::Photo | FileCategory::Screenshot | FileCategory::Graphic
    ) {
        return None;
    }

    // 4. Filename vendor hint (meaningful non-boilerplate token).
    if let Some((vendor, raw_tok)) = vendor_from_filename(filename) {
        return Some(FieldMatch {
            value: vendor,
            raw_match: raw_tok,
            source: EvidenceSource::FileMetadata,
            detail: "Vendor hint extracted from original filename".to_string(),
        });
    }

    None
}

fn extract_subject(
    filename: &str,
    text: &str,
    metadata: &BTreeMap<String, String>,
    vendor: Option<&str>,
    category: FileCategory,
) -> Option<FieldMatch> {
    // 1. Metadata title (e.g. PDF / Office title)
    if let Some(title) = metadata
        .get("title")
        .map(|s| s.trim())
        .filter(|s| s.len() >= 2 && !is_generic_header(s))
    {
        return Some(FieldMatch {
            value: clean_subject(title),
            raw_match: title.to_string(),
            source: EvidenceSource::FileMetadata,
            detail: "Embedded document title metadata".to_string(),
        });
    }

    // 2. Markdown H1 heading or explicit Subject/Course/Project line
    if let Some(caps) = subject_line_regex().captures(text) {
        let raw = caps[1].trim();
        let cleaned = clean_subject(raw);
        if cleaned.len() >= 2 && !is_generic_header(&cleaned) {
            return Some(FieldMatch {
                value: cleaned,
                raw_match: caps[0].trim().to_string(),
                source: EvidenceSource::KnownDocumentPattern,
                detail: "Heading or subject line in document text".to_string(),
            });
        }
    }

    // 3. Meaningful words from original filename stem (excluding dates, boilerplate, and vendor)
    let stem = strip_filename_ext(filename);
    let vendor_lower = vendor.unwrap_or("").to_ascii_lowercase();
    let cat_lower = category.display_label().to_ascii_lowercase();
    let meaningful: Vec<String> = stem
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| {
            let lower = tok.to_ascii_lowercase();
            tok.len() >= 2
                && !tok.chars().all(|c| c.is_ascii_digit())
                && !is_filename_noise(&lower)
                && lower != cat_lower
                && (vendor_lower.is_empty()
                    || !vendor_lower.split_whitespace().any(|vw| vw == lower))
        })
        .take(4)
        .map(title_case_token)
        .collect();

    if !meaningful.is_empty() {
        let value = meaningful.join(" ");
        return Some(FieldMatch {
            value,
            raw_match: stem.to_string(),
            source: EvidenceSource::FileMetadata,
            detail: "Subject derived from original filename stem".to_string(),
        });
    }

    None
}

fn vendor_from_origin_host(host: &str) -> Option<String> {
    let lower = host.to_ascii_lowercase();
    let known: &[(&str, &str)] = &[
        ("stripe.com", "Stripe"),
        ("aws.amazon.com", "Amazon AWS"),
        ("amazon.com", "Amazon"),
        ("github.com", "GitHub"),
        ("gitlab.com", "GitLab"),
        ("adobe.com", "Adobe"),
        ("apple.com", "Apple"),
        ("google.com", "Google"),
        ("microsoft.com", "Microsoft"),
        ("paypal.com", "PayPal"),
        ("chase.com", "Chase"),
        ("irs.gov", "IRS"),
        ("hmrc.gov.uk", "HMRC"),
        ("lufthansa.com", "Lufthansa"),
        ("delta.com", "Delta"),
        ("united.com", "United"),
        ("uber.com", "Uber"),
        ("airbnb.com", "Airbnb"),
        ("cloudflare.com", "Cloudflare"),
        ("digitalocean.com", "DigitalOcean"),
        ("vercel.com", "Vercel"),
        ("openai.com", "OpenAI"),
        ("anthropic.com", "Anthropic"),
    ];
    for (suffix, brand) in known {
        if lower == *suffix || lower.ends_with(&format!(".{suffix}")) {
            return Some((*brand).to_string());
        }
    }

    // Generic SLD extraction for hosts like `billing.acme-corp.com` -> `Acme Corp`
    let labels: Vec<&str> = lower.split('.').filter(|l| !l.is_empty()).collect();
    if labels.len() >= 2 {
        let sld = labels[labels.len() - 2];
        if sld.len() >= 2 && !matches!(sld, "co" | "com" | "org" | "gov" | "edu" | "net") {
            let pretty = sld
                .split('-')
                .filter(|p| !p.is_empty())
                .map(title_case_token)
                .collect::<Vec<_>>()
                .join(" ");
            if !pretty.is_empty() {
                return Some(pretty);
            }
        }
    }
    None
}

fn vendor_from_filename(filename: &str) -> Option<(String, String)> {
    let stem = strip_filename_ext(filename);
    let tokens: Vec<&str> = stem
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for tok in tokens {
        let lower = tok.to_ascii_lowercase();
        if tok.len() >= 3
            && tok.chars().all(|c| c.is_ascii_alphabetic())
            && !is_filename_noise(&lower)
            && !is_generic_header(&lower)
        {
            return Some((title_case_token(tok), tok.to_string()));
        }
    }
    None
}

fn strip_filename_ext(filename: &str) -> &str {
    crate::safety::sanitize::split_locked_extension(filename).0
}

fn clean_vendor_name(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '#' | '*' | '-' | '_' | ':' | ';' | ',' | '.'));
    let words: Vec<String> = trimmed
        .split_whitespace()
        .take(5)
        .map(|w| {
            if w.chars().all(|c| c.is_ascii_uppercase()) && w.len() > 3 {
                title_case_token(w)
            } else {
                w.to_string()
            }
        })
        .collect();
    words.join(" ")
}

fn clean_subject(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('#')
        .split_whitespace()
        .take(6)
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_case_token(tok: &str) -> String {
    let mut chars = tok.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut out = String::new();
            for ch in first.to_uppercase() {
                out.push(ch);
            }
            for ch in chars {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
            out
        }
    }
}

fn is_generic_header(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "invoice"
            | "tax invoice"
            | "receipt"
            | "payment receipt"
            | "statement"
            | "bank statement"
            | "monthly statement"
            | "monthly bank statement"
            | "boarding pass"
            | "e-ticket"
            | "confidential"
            | "document"
            | "untitled"
            | "page 1"
            | "summary"
            | "bill"
            | "order"
            | "contract"
            | "agreement"
            | "resume"
            | "curriculum vitae"
            | "screenshot"
            | "scan"
    )
}

fn is_filename_noise(lower: &str) -> bool {
    matches!(
        lower,
        "scan"
            | "img"
            | "dsc"
            | "dscn"
            | "pxl"
            | "mvimg"
            | "dcim"
            | "screenshot"
            | "screen"
            | "shot"
            | "capture"
            | "snip"
            | "invoice"
            | "receipt"
            | "statement"
            | "document"
            | "doc"
            | "file"
            | "final"
            | "copy"
            | "draft"
            | "new"
            | "untitled"
            | "download"
            | "jan"
            | "feb"
            | "mar"
            | "apr"
            | "may"
            | "jun"
            | "jul"
            | "aug"
            | "sep"
            | "oct"
            | "nov"
            | "dec"
            | "january"
            | "february"
            | "march"
            | "april"
            | "june"
            | "july"
            | "august"
            | "september"
            | "october"
            | "november"
            | "december"
    )
}

/// Format an optional UNIX nanosecond mtime as `YYYY-MM-DD` (UTC) for `NameBuilder` date fallback.
pub fn format_mtime_date(mtime_ns: Option<i64>) -> Option<String> {
    let ns = mtime_ns?;
    let dt = chrono::DateTime::from_timestamp_nanos(ns);
    let d = dt.date_naive();
    if d.year() >= 1970 {
        Some(d.format("%Y-%m-%d").to_string())
    } else {
        None
    }
}

// --- Lazily compiled regexes (`OnceLock`) ---

fn mrz_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"P<[A-Z]{3}[A-Z<]{5,}").expect("valid mrz regex"))
}

fn iban_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b[A-Z]{2}\d{2}[A-Z0-9]{11,30}\b").expect("valid iban regex"))
}

fn exif_date_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(\d{4})[:\-/](\d{2})[:\-/](\d{2})(?:\b|T\d{2}:)")
            .expect("valid exif date regex")
    })
}

fn iso_date_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b((?:199|20[0-9])\d)[-/](0[1-9]|1[0-2])[-/](0[1-9]|[12]\d|3[01])\b")
            .expect("valid iso date regex")
    })
}

fn labeled_date_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?im)(?:invoice\s+date|statement\s+date|bill\s+date|order\s+date|purchase\s+date|transaction\s+date|departure|dated|date)\s*[:#-]?\s*([A-Za-z]{3,9}\s+\d{1,2},?\s+\d{4}|\d{1,2}\s+[A-Za-z]{3,9}\s+\d{4}|\d{4}[-/]\d{2}[-/]\d{2}|\d{1,2}[-/]\d{1,2}[-/]\d{4})",
        )
        .expect("valid labeled date regex")
    })
}

fn month_first_date_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(Jan(?:uary)?|Feb(?:ruary)?|Mar(?:ch)?|Apr(?:il)?|May|Jun(?:e)?|Jul(?:y)?|Aug(?:ust)?|Sep(?:t|tember)?|Oct(?:ober)?|Nov(?:ember)?|Dec(?:ember)?)\s+(\d{1,2}),?\s+(\d{4})\b",
        )
        .expect("valid month-first date regex")
    })
}

fn day_first_date_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(\d{1,2})\s+(Jan(?:uary)?|Feb(?:ruary)?|Mar(?:ch)?|Apr(?:il)?|May|Jun(?:e)?|Jul(?:y)?|Aug(?:ust)?|Sep(?:t|tember)?|Oct(?:ober)?|Nov(?:ember)?|Dec(?:ember)?)\s+(\d{4})\b",
        )
        .expect("valid day-first date regex")
    })
}

fn slash_dmy_mdy_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(\d{1,2})[-/](\d{1,2})[-/](\d{4})\b").expect("valid slash date regex")
    })
}

fn filename_sep_date_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"((?:199|20[0-9])\d)[-_](0[1-9]|1[0-2])[-_](0[1-9]|[12]\d|3[01])")
            .expect("valid filename sep date regex")
    })
}

fn filename_compact_date_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:^|[^\d])((?:199|20[0-9])\d)(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])(?:[^\d]|$)")
            .expect("valid filename compact date regex")
    })
}

fn prefixed_ref_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:INV|REC|ORD|BILL|PNR|TKT|REF)[-# ]?[A-Z0-9]{2,}(?:-[A-Z0-9]{2,})?\b")
            .expect("valid prefixed ref regex")
    })
}

fn labeled_ref_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?im)\b(?:invoice|receipt|order|bill|reference|ref|confirmation|booking|policy|ticket)\s*(?:no\.?|number|#|id)?\s*[:#-]\s*([A-Z0-9][A-Z0-9\-]{2,24})\b",
        )
        .expect("valid labeled ref regex")
    })
}

// Match complete Western (1,234,567), Indian (12,34,567) and ungrouped
// amounts before the word boundary can terminate a match at a comma.
const AMOUNT: &str = r"((?:\d{1,3}(?:,\d{3})+|\d{1,2}(?:,\d{2})+,\d{3}|\d+)(?:\.\d{1,3})?)";
const ISO_CURRENCY: &str =
    r"(USD|EUR|GBP|INR|CAD|AUD|CHF|JPY|SGD|NZD|HKD|SEK|NOK|DKK|MXN|BRL|ZAR|KRW|CNY)";

fn iso_prefix_amount_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(r"\b{ISO_CURRENCY}\s+{AMOUNT}\b"))
            .expect("valid iso prefix amount regex")
    })
}

fn iso_suffix_amount_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(r"\b{AMOUNT}\s+{ISO_CURRENCY}\b"))
            .expect("valid iso suffix amount regex")
    })
}

fn symbol_amount_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(r"(US\$|CA\$|AU\$|A\$|S\$|[$€£₹¥])\s?{AMOUNT}\b"))
            .expect("valid symbol amount regex")
    })
}

fn labeled_vendor_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?im)^(?:vendor|merchant|from|billed\s+by|issued\s+by|payee|seller|company|airline|bank|clinic|provider)\s*:\s*([^\r\n]{2,60})$",
        )
        .expect("valid labeled vendor regex")
    })
}

fn subject_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^(?:#\s+|(?:subject|title|course|project|re)\s*:\s*)([^\r\n]{2,80})$")
            .expect("valid subject regex")
    })
}
