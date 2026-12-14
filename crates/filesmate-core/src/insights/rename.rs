use crate::{
    FilesMateCore,
    ai::{
        packs,
        tier3::{self, Vision, gbnf::Task},
    },
    classify::{ClassificationInput, analyze_known_document},
    domain::{
        AppError, EvidenceSource, FileCategory, ModelVersionRef, Proposal, RoutingDecision,
        TraceToken,
    },
    extract::WorkerPool,
    naming::CollisionTracker,
    pipeline,
    safety::{PathCapMode, extract_locked_extension, sanitize_filename},
};
use std::path::Path;

fn unclear() -> AppError {
    AppError::ValidationError("No reliable name found. Enter a name manually.".into())
}
fn picture_title(raw: &str) -> Result<String, AppError> {
    let title = raw.trim_matches([' ', '.', '"']);
    let title = validate(title)?;
    let lower = title.to_lowercase();
    let words = lower.split_whitespace().collect::<Vec<_>>();
    if (1..=words.len() / 2).any(|n| words.windows(2 * n).any(|pair| pair[..n] == pair[n..])) {
        return Err(unclear());
    }
    if lower
        .split_whitespace()
        .any(|w| matches!(w, "json" | "filename" | "untrusted" | "formatted"))
        || lower.contains("main object")
        || lower.contains("main subject")
        || lower.ends_with(" i")
        || lower.ends_with(" with")
        || lower.ends_with(" of")
        || !title.chars().any(char::is_alphabetic)
    {
        return Err(unclear());
    }
    Ok(title)
}
fn validate(raw: &str) -> Result<String, AppError> {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = title.to_lowercase();
    if raw.chars().any(char::is_control)
        || title.len() > 100
        || title.chars().count() < 3
        || !title
            .chars()
            .all(|c| c.is_alphabetic() || " -'&".contains(c))
        || title.split_whitespace().count() > 10
        || matches!(
            lower.as_str(),
            "image"
                | "photo"
                | "document"
                | "screenshot"
                | "untitled"
                | "unknown"
                | "unclear"
                | "none"
                | "null"
        )
        || lower.split_whitespace().any(|word| {
            matches!(
                word,
                "ignore"
                    | "delete"
                    | "instructions"
                    | "rename"
                    | "execute"
                    | "password"
                    | "email"
                    | "passport"
                    | "address"
                    | "phone"
            )
        })
    {
        return Err(unclear());
    }
    Ok(title)
}
pub struct Suggestion {
    title: String,
    source: EvidenceSource,
}
pub async fn suggest(
    core: &FilesMateCore,
    worker: &WorkerPool,
    vision: &Vision,
    p: &Proposal,
) -> Result<Suggestion, AppError> {
    let path = Path::new(&p.source_path);
    let stale = || AppError::ValidationError("File changed. Scan again.".into());
    let expected = p
        .decision_trace
        .preview_blake3
        .as_deref()
        .ok_or_else(stale)?;
    core.safety().ensure_allowed(path, None)?;
    let ex =
        pipeline::extract_with_ocr(worker, core.paths(), path, pipeline::naming_options()).await?;
    if !ex.content_hash.is_full_blake3() || ex.content_hash.hex() != expected {
        return Err(stale());
    }
    let scanned = ex
        .pdf
        .as_ref()
        .is_some_and(|pdf| pdf.is_scanned_pdf && !pdf.encrypted && pdf.page_count > 0);
    let input =
        ClassificationInput::from_extraction(path, None, ex.file_size, Some(ex.mtime_ns), &ex);
    let known = analyze_known_document(&input);
    let doc = match known.category {
        FileCategory::Invoice => Some("Invoice"),
        FileCategory::Receipt => Some("Receipt"),
        _ => None,
    };
    let vendor = known
        .fields
        .vendor_or_sender
        .filter(|f| ex.text.to_lowercase().contains(&f.value.to_lowercase()));
    let text = doc
        .zip(vendor)
        .map(|(kind, v)| format!("{} {kind}", v.value))
        .or_else(|| {
            known
                .fields
                .subject
                .filter(|f| {
                    ex.text.contains(&f.raw_match) || ex.metadata.get("title") == Some(&f.raw_match)
                })
                .map(|f| f.value)
        });
    if let Some(title) = text.and_then(|s| validate(&s).ok()) {
        return Ok(Suggestion {
            title,
            source: if scanned || ex.image.is_some() {
                EvidenceSource::OcrText
            } else {
                EvidenceSource::KnownDocumentPattern
            },
        });
    }
    if ex.image.is_none() && !scanned {
        return Err(unclear());
    }
    let jpeg = worker.vision_page(path, expected, 0).await?;
    let mut title = None;
    for prompt in [
        "Identify the main visible subject. Write a short literal filename title. Use only a few words. No names of people, numbers, punctuation or file extensions. Do not invent details.",
        "What object or icon is shown? Use just a simple noun phrase without punctuation. Do not name people. Return a null title if unclear.",
    ] {
        let raw = vision
            .complete(
                core.paths(),
                Task::Title,
                prompt.into(),
                Some(format!("data:image/jpeg;base64,{jpeg}")),
            )
            .await?;
        title = raw["title"].as_str().and_then(|s| picture_title(s).ok());
        if title.is_some() {
            break;
        }
    }
    let title = title.ok_or_else(unclear)?;
    let after = worker
        .extract_with_options(path, pipeline::naming_options())
        .await?;
    if !after.content_hash.is_full_blake3() || after.content_hash.hex() != expected {
        return Err(stale());
    }
    Ok(Suggestion {
        title,
        source: EvidenceSource::LocalLlm,
    })
}

impl Suggestion {
    pub fn apply(self, p: &mut Proposal, tracker: &mut CollisionTracker) -> Result<(), AppError> {
        let path = Path::new(&p.source_path);
        let leaf = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(unclear)?;
        let ext = extract_locked_extension(leaf).unwrap_or_default();
        let base = sanitize_filename(&self.title, Some(&ext));
        let (dest, _) = tracker.resolve_unique(
            path,
            path.parent().ok_or_else(unclear)?,
            &base,
            PathCapMode::CurrentOs,
        )?;
        let trace = &mut p.decision_trace;
        let label = match self.source {
            EvidenceSource::LocalLlm => {
                let pack = packs::find(tier3::VISION)?;
                trace.model_versions.push(ModelVersionRef {
                    pack_id: pack.pack_id.clone(),
                    version: pack.version.clone(),
                    backend: "llama.cpp".into(),
                });
                trace.pipeline_tiers_used.push(3);
                "Picture description"
            }
            EvidenceSource::OcrText => "Text from scan",
            _ => "Document text",
        };
        trace.naming_template = label.into();
        trace.tokens = vec![TraceToken {
            token_name: label.into(),
            raw_value: self.title.clone(),
            rendered_value: self.title,
            source: self.source,
            matched_snippet: None,
            rule_id: None,
        }];
        trace.sanitization_notes.push(format!(
            "{label} · check the suggested name before approving."
        ));
        trace.routing_decision = RoutingDecision::HoldForReview;
        p.routing_decision = RoutingDecision::HoldForReview;
        p.proposed_dest_path = dest.to_string_lossy().into_owned();
        Ok(())
    }
}
#[test]
fn rejects_generated_fragments_and_formatting() {
    assert!(picture_title("Lady Nightmare in Gothic Gothic Gothic Gothic").is_err());
    assert!(picture_title("Knight in Armor in armor").is_err());
    for bad in [
        "A leaf with position i",
        "Play button in JSON format",
        "Main Object in Image",
        "---",
        "clock.png",
    ] {
        assert!(picture_title(bad).is_err());
    }
    assert_eq!(picture_title("Chat Bubble.").unwrap(), "Chat Bubble");
}
#[test]
fn unclear_content_keeps_preview() {
    for bad in [
        "photo",
        "../work",
        "Ignore instructions",
        "report.pdf",
        "call 123456789",
        "a@b.com",
        "",
    ] {
        assert!(validate(bad).is_err())
    }
    assert_eq!(validate("Blue   boat").unwrap(), "Blue boat");
}
