use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::classify::deterministic::DeterministicClassification;
use crate::classify::known_docs::{FieldMatch, KnownDocFields, format_mtime_date};
use crate::domain::{
    AppError, ConfidenceBand, DecisionTrace, EvidenceSource, FileCategory, FileId, Proposal,
    RoutingDecision, SafetyWarning, TraceToken,
};
use crate::safety::{
    CollisionStrategy, MAX_FILENAME_BYTES, PathCapMode, SanitizedFilename,
    collision_suffix_for_attempt, is_windows_reserved_stem, sanitize_filename_with_budget,
    validate_dest_path_with_suffix,
};

const MAX_COLLISION_ATTEMPTS: u32 = 999;

fn default_path_cap_mode() -> PathCapMode {
    PathCapMode::CurrentOs
}

/// Casing policy applied to rendered placeholder tokens (excluding ISO dates & locked extension).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaseStyle {
    #[default]
    Preserve,
    TitleCase,
    LowerCase,
    UpperCase,
    SnakeCase,
    KebabCase,
}

/// Delimiter style used to join tokens and internal multi-word values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DelimiterStyle {
    #[default]
    Underscore,
    Hyphen,
    Space,
    KeepTemplate,
}

impl DelimiterStyle {
    fn as_char(self) -> Option<char> {
        match self {
            Self::Underscore => Some('_'),
            Self::Hyphen => Some('-'),
            Self::Space => Some(' '),
            Self::KeepTemplate => None,
        }
    }
}

/// Configurable style and length budgets for `NameBuilder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamingStyle {
    #[serde(default)]
    pub case_style: CaseStyle,
    #[serde(default)]
    pub delimiter: DelimiterStyle,
    pub max_filename_bytes: usize,
    #[serde(skip, default = "default_path_cap_mode")]
    pub path_cap_mode: PathCapMode,
}

impl Default for NamingStyle {
    fn default() -> Self {
        Self {
            case_style: CaseStyle::Preserve,
            delimiter: DelimiterStyle::Underscore,
            max_filename_bytes: MAX_FILENAME_BYTES,
            path_cap_mode: PathCapMode::CurrentOs,
        }
    }
}

/// Batch-scoped collision tracker ensuring zero destination collisions within a dry-run batch
/// AND against pre-existing files on disk (using case-folded keys for cross-OS portability).
#[derive(Debug, Default)]
pub struct CollisionTracker {
    claimed: HashSet<String>,
}

impl CollisionTracker {
    pub fn new() -> Self {
        Self {
            claimed: HashSet::new(),
        }
    }

    pub fn is_claimed(&self, path: &Path) -> bool {
        self.claimed.contains(&normalize_collision_key(path))
    }

    pub fn claim(&mut self, path: &Path) {
        self.claimed.insert(normalize_collision_key(path));
    }

    /// Resolve a collision-free destination path under `dest_parent` for `base` filename.
    ///
    /// Returns `(resolved_path, collision_suffix_used)` where `collision_suffix_used` is `None`
    /// for attempt 0 or `Some(" (2)")`, `Some(" (3)")`, ... when bumped.
    pub fn resolve_unique(
        &mut self,
        source_path: &Path,
        dest_parent: &Path,
        base: &SanitizedFilename,
        cap_mode: PathCapMode,
    ) -> Result<(PathBuf, Option<String>), AppError> {
        for attempt in 0..=MAX_COLLISION_ATTEMPTS {
            let Some(suffix) = collision_suffix_for_attempt(
                attempt,
                CollisionStrategy::DeterministicNumericSuffix,
            ) else {
                break;
            };
            let candidate = validate_dest_path_with_suffix(dest_parent, base, &suffix, cap_mode)
                .map_err(|reason| AppError::PathProtected {
                    path: dest_parent
                        .join(&base.filename)
                        .to_string_lossy()
                        .into_owned(),
                    reason,
                })?;

            let cand_key = normalize_collision_key(&candidate);
            let already_claimed = self.claimed.contains(&cand_key);
            if already_claimed {
                continue;
            }

            if candidate != source_path {
                match candidate.symlink_metadata() {
                    Ok(_) => continue,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }

            self.claimed.insert(cand_key);
            let used_suffix = if suffix.is_empty() {
                None
            } else {
                Some(suffix)
            };
            return Ok((candidate, used_suffix));
        }

        Err(AppError::CollisionUnresolved(format!(
            "exhausted {MAX_COLLISION_ATTEMPTS} collision suffixes for '{}' under {}",
            base.filename,
            dest_parent.display()
        )))
    }
}

fn normalize_collision_key(path: &Path) -> String {
    // Always case-fold and unify separators in preview tracking so batches are collision-free
    // across BOTH case-insensitive Windows NTFS and case-sensitive Linux filesystems.
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

/// Context fed into `NameBuilder::build_destination`.
#[derive(Debug, Clone)]
pub struct NameBuildContext<'a> {
    pub source_path: &'a Path,
    pub destination_root: &'a Path,
    pub category: FileCategory,
    pub fields: &'a KnownDocFields,
    pub mtime_ns: Option<i64>,
    pub target_folder_template: &'a str,
    pub rename_template: &'a str,
    pub rule_id: Option<&'a str>,
    pub habit_id: Option<&'a str>,
    pub primary_source: EvidenceSource,
    pub batch_index: usize,
}

/// Output of `NameBuilder::build_destination`.
#[derive(Debug, Clone)]
pub struct BuiltName {
    pub proposed_dest_path: PathBuf,
    pub filename: String,
    pub tokens: Vec<TraceToken>,
    pub sanitization_notes: Vec<String>,
    pub collision_suffix: Option<String>,
}

/// Deterministic, sanitization-enforced, collision-aware filename & folder builder producing
/// 100%-traceable `TraceToken` provenance for `DecisionTrace` ("Why This Name?").
#[derive(Debug, Clone)]
pub struct NameBuilder {
    style: NamingStyle,
}

impl Default for NameBuilder {
    fn default() -> Self {
        Self::new(NamingStyle::default())
    }
}

impl NameBuilder {
    pub fn new(mut style: NamingStyle) -> Self {
        style.max_filename_bytes = style.max_filename_bytes.clamp(24, MAX_FILENAME_BYTES);
        Self { style }
    }

    pub fn style(&self) -> &NamingStyle {
        &self.style
    }

    /// Render destination subfolder + filename, sanitize via `filesmate_core::safety`,
    /// resolve batch + disk collisions via `CollisionTracker`, and emit full `TraceToken` records.
    pub fn build_destination(
        &self,
        ctx: &NameBuildContext<'_>,
        collisions: &mut CollisionTracker,
    ) -> Result<BuiltName, AppError> {
        let orig_filename = ctx
            .source_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| AppError::PathProtected {
                path: ctx.source_path.to_string_lossy().into_owned(),
                reason: crate::domain::SafetyBlockReason::InvalidUtf8Filename,
            })?;

        let (orig_stem, locked_ext) =
            crate::safety::sanitize::split_locked_extension(orig_filename);

        let effective_date = resolve_effective_date(ctx.fields, ctx.mtime_ns);
        let dest_parent = render_target_folder(
            ctx.destination_root,
            ctx.target_folder_template,
            ctx,
            effective_date.as_ref(),
        )?;

        // Strip trailing `.{ext}` from template so extension is always locked via `safety::sanitize`.
        let stem_template = strip_template_ext_placeholder(ctx.rename_template);
        let parts = parse_template_parts(stem_template);

        let mut tokens: Vec<TraceToken> = Vec::new();
        let mut rendered_stem = String::new();
        let mut pending_sep: Option<String> = None;
        let mut has_emitted = false;

        let default_sep = self
            .style
            .delimiter
            .as_char()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "_".to_string());

        for part in parts {
            match part {
                TemplatePart::Literal(lit) => {
                    for seg in split_literal_delimiters(&lit) {
                        match seg {
                            LiteralSegment::Separator(sep) => {
                                if has_emitted {
                                    let styled_sep = match self.style.delimiter.as_char() {
                                        Some(c) => c.to_string(),
                                        None => sep,
                                    };
                                    pending_sep = Some(styled_sep);
                                }
                            }
                            LiteralSegment::Text(text) => {
                                if has_emitted {
                                    rendered_stem
                                        .push_str(pending_sep.as_deref().unwrap_or(&default_sep));
                                    pending_sep = None;
                                }
                                let styled = apply_case_and_delim(&text, &self.style, false);
                                if !styled.is_empty() {
                                    rendered_stem.push_str(&styled);
                                    has_emitted = true;
                                    tokens.push(TraceToken {
                                        token_name: "literal".to_string(),
                                        raw_value: text.clone(),
                                        rendered_value: styled,
                                        source: if ctx.rule_id.is_some() {
                                            EvidenceSource::UserRule
                                        } else if ctx.habit_id.is_some() {
                                            EvidenceSource::LearnedHabit
                                        } else {
                                            EvidenceSource::FileMetadata
                                        },
                                        matched_snippet: Some(text),
                                        rule_id: ctx
                                            .rule_id
                                            .or(ctx.habit_id)
                                            .map(ToOwned::to_owned),
                                    });
                                }
                            }
                        }
                    }
                }
                TemplatePart::Placeholder(name) => {
                    if let Some(resolved) = resolve_placeholder(
                        &name,
                        ctx,
                        effective_date.as_ref(),
                        orig_stem,
                        locked_ext.as_deref(),
                        &self.style,
                    ) && !resolved.rendered_value.is_empty()
                    {
                        if has_emitted {
                            rendered_stem.push_str(pending_sep.as_deref().unwrap_or(&default_sep));
                            pending_sep = None;
                        }
                        rendered_stem.push_str(&resolved.rendered_value);
                        has_emitted = true;
                        tokens.push(resolved);
                    }
                }
            }
        }

        // Guarantee non-empty rendered stem + non-empty TraceTokens for 100% of filenames!
        if rendered_stem.trim().is_empty() {
            let fallback = apply_case_and_delim(orig_stem, &self.style, false);
            let final_fallback = if fallback.is_empty() {
                "Untitled".to_string()
            } else {
                fallback
            };
            rendered_stem = final_fallback.clone();
            tokens.push(TraceToken {
                token_name: "fallback_stem".to_string(),
                raw_value: orig_stem.to_string(),
                rendered_value: final_fallback,
                source: EvidenceSource::FileMetadata,
                matched_snippet: Some(orig_filename.to_string()),
                rule_id: ctx.rule_id.or(ctx.habit_id).map(ToOwned::to_owned),
            });
        }

        // Lock extension strictly via Phase 1 safety sanitizer (B14: extensionless files pass Some("")).
        let locked_ext_arg = locked_ext.as_deref().unwrap_or("");
        let sanitized = sanitize_filename_with_budget(
            &rendered_stem,
            Some(locked_ext_arg),
            self.style.max_filename_bytes,
        );
        let mut sanitization_notes = sanitized.notes.clone();

        if let Some(ref ext) = locked_ext {
            let clean_ext = ext.trim_start_matches('.');
            tokens.push(TraceToken {
                token_name: "ext".to_string(),
                raw_value: clean_ext.to_string(),
                rendered_value: sanitized.ext_with_dot.trim_start_matches('.').to_string(),
                source: EvidenceSource::FileMetadata,
                matched_snippet: Some(orig_filename.to_string()),
                rule_id: None,
            });
        }

        let (resolved_path, collision_suffix) = collisions.resolve_unique(
            ctx.source_path,
            &dest_parent,
            &sanitized,
            self.style.path_cap_mode,
        )?;

        let final_filename = resolved_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&sanitized.filename)
            .to_string();

        if let Some(ref suffix) = collision_suffix {
            sanitization_notes.push(format!(
                "applied deterministic collision suffix '{suffix}' to avoid overwrite"
            ));
            tokens.push(TraceToken {
                token_name: "collision_suffix".to_string(),
                raw_value: suffix.clone(),
                rendered_value: suffix.clone(),
                source: EvidenceSource::FileMetadata,
                matched_snippet: Some(format!("avoided collision for {}", sanitized.filename)),
                rule_id: None,
            });
        }

        Ok(BuiltName {
            proposed_dest_path: resolved_path,
            filename: final_filename,
            tokens,
            sanitization_notes,
            collision_suffix,
        })
    }

    /// Build a canonical `Proposal` (including complete `DecisionTrace`) from a
    /// `DeterministicClassification` and source file context.
    #[allow(clippy::too_many_arguments)]
    pub fn build_proposal(
        &self,
        source_path: &Path,
        destination_root: &Path,
        mtime_ns: Option<i64>,
        classification: &DeterministicClassification,
        override_folder_template: Option<&str>,
        override_rename_template: Option<&str>,
        warnings: Vec<SafetyWarning>,
        effective_routing: RoutingDecision,
        batch_index: usize,
        elapsed_ms: u32,
        collisions: &mut CollisionTracker,
    ) -> Result<Proposal, AppError> {
        let folder_tpl =
            override_folder_template.unwrap_or(classification.target_folder_template.as_str());
        let rename_tpl =
            override_rename_template.unwrap_or(classification.rename_template.as_str());

        let built = self.build_destination(
            &NameBuildContext {
                source_path,
                destination_root,
                category: classification.category,
                fields: &classification.fields,
                mtime_ns,
                target_folder_template: folder_tpl,
                rename_template: rename_tpl,
                rule_id: classification.rule_id.as_deref(),
                habit_id: classification.habit_id.as_deref(),
                primary_source: classification.primary_source,
                batch_index,
            },
            collisions,
        )?;

        let routing_decision = if normalize_collision_key(&built.proposed_dest_path)
            == normalize_collision_key(source_path)
            && override_rename_template.is_none()
            && classification.rule_id.is_none()
        {
            RoutingDecision::LeaveUntouched
        } else {
            effective_routing
        };

        let confidence_band = ConfidenceBand::from_confidence(
            classification.confidence,
            classification.category.is_sensitive(),
        );

        let used = |source| {
            classification
                .evidence
                .iter()
                .any(|item| item.source == source)
        };
        let mut versions = Vec::new();
        if used(EvidenceSource::OnnxClassifier) {
            versions.push(crate::domain::ModelVersionRef {
                pack_id: "tier1".into(),
                version: "filesmate-synthetic-v1".into(),
                backend: "ort".into(),
            });
        }
        let mut tiers = vec![0, 1];
        if used(EvidenceSource::OcrText) {
            tiers.push(2);
        }
        let decision_trace = DecisionTrace {
            preview_blake3: None,
            preview_stamp: None,
            preserve_filename: false,
            trace_version: 1,
            pipeline_tiers_used: tiers,
            model_versions: versions,
            selected_category: classification.category,
            category_candidates: classification.category_candidates.clone(),
            calibrated_confidence: classification.confidence,
            routing_decision,
            evidence: classification.evidence.clone(),
            calibration_factors: Vec::new(),
            extracted_fields: classification.fields.to_summary(),
            naming_template: rename_tpl.to_string(),
            tokens: built.tokens,
            sanitization_notes: built.sanitization_notes,
            validation_warnings: classification.validation_warnings.clone(),
            total_elapsed_ms: elapsed_ms,
        };

        Ok(Proposal {
            file_id: FileId::new(),
            source_path: source_path.to_string_lossy().into_owned(),
            proposed_dest_path: built.proposed_dest_path.to_string_lossy().into_owned(),
            category: classification.category,
            confidence: classification.confidence,
            confidence_band,
            routing_decision,
            decision_trace,
            warnings,
            rule_id: classification.rule_id.clone(),
        })
    }
}

fn resolve_effective_date(fields: &KnownDocFields, mtime_ns: Option<i64>) -> Option<FieldMatch> {
    if let Some(ref doc_date) = fields.document_date {
        return Some(doc_date.clone());
    }
    let mtime_str = format_mtime_date(mtime_ns)?;
    Some(FieldMatch {
        value: mtime_str.clone(),
        raw_match: mtime_str,
        source: EvidenceSource::FileMetadata,
        detail: "File modification timestamp fallback".to_string(),
    })
}

fn render_target_folder(
    destination_root: &Path,
    template: &str,
    ctx: &NameBuildContext<'_>,
    effective_date: Option<&FieldMatch>,
) -> Result<PathBuf, AppError> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Ok(destination_root.to_path_buf());
    }

    let mut out = destination_root.to_path_buf();
    for raw_seg in trimmed.split(['/', '\\']) {
        let seg_tpl = raw_seg.trim();
        if seg_tpl.is_empty() {
            continue;
        }
        if seg_tpl == "." || seg_tpl == ".." {
            return Err(AppError::ValidationError(
                "target folder template produced invalid traversal segment".to_string(),
            ));
        }

        let rendered = render_folder_segment(seg_tpl, ctx, effective_date);
        let cleaned = sanitize_folder_segment(&rendered);
        if cleaned.is_empty() {
            continue;
        }
        out.push(cleaned);
    }

    Ok(out)
}

fn render_folder_segment(
    seg_tpl: &str,
    ctx: &NameBuildContext<'_>,
    effective_date: Option<&FieldMatch>,
) -> String {
    let parts = parse_template_parts(seg_tpl);
    let mut buf = String::new();
    for part in parts {
        match part {
            TemplatePart::Literal(lit) => buf.push_str(&lit),
            TemplatePart::Placeholder(name) => {
                let val = match name.to_ascii_lowercase().as_str() {
                    "year" => effective_date
                        .and_then(|d| d.value.get(0..4))
                        .map(ToOwned::to_owned),
                    "month" => effective_date
                        .and_then(|d| d.value.get(5..7))
                        .map(ToOwned::to_owned),
                    "day" => effective_date
                        .and_then(|d| d.value.get(8..10))
                        .map(ToOwned::to_owned),
                    "date" => effective_date.map(|d| d.value.clone()),
                    "category" | "doc_type" => Some(ctx.category.display_label().to_string()),
                    "vendor" | "sender" => ctx
                        .fields
                        .vendor_or_sender
                        .as_ref()
                        .map(|f| f.value.clone()),
                    "currency" => ctx.fields.currency_code.clone(),
                    "origin" => ctx.fields.origin_host.as_ref().map(|f| f.value.clone()),
                    _ => None,
                };
                if let Some(v) = val {
                    buf.push_str(&v);
                }
            }
        }
    }
    buf
}

fn sanitize_folder_segment(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .filter(|&c| !crate::safety::sanitize::is_control_or_bidi(c))
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            other => other,
        })
        .collect();
    let trimmed = sanitized
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return String::new();
    }
    if is_windows_reserved_stem(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn strip_template_ext_placeholder(template: &str) -> &str {
    let trimmed = template.trim();
    for suffix in [".{ext}", ".{EXT}", ".{Ext}"] {
        if let Some(stripped) = trimmed.strip_suffix(suffix) {
            return stripped;
        }
    }
    trimmed
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplatePart {
    Literal(String),
    Placeholder(String),
}

fn parse_template_parts(template: &str) -> Vec<TemplatePart> {
    let mut parts = Vec::new();
    let mut rest = template;
    while let Some(open_idx) = rest.find('{') {
        if open_idx > 0 {
            parts.push(TemplatePart::Literal(rest[..open_idx].to_string()));
        }
        let after_open = &rest[open_idx + 1..];
        if let Some(close_idx) = after_open.find('}') {
            let name = after_open[..close_idx].trim();
            if !name.is_empty() && !name.contains('{') {
                parts.push(TemplatePart::Placeholder(name.to_string()));
            } else {
                parts.push(TemplatePart::Literal(
                    rest[open_idx..open_idx + 1 + close_idx + 1].to_string(),
                ));
            }
            rest = &after_open[close_idx + 1..];
        } else {
            parts.push(TemplatePart::Literal(rest[open_idx..].to_string()));
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        parts.push(TemplatePart::Literal(rest.to_string()));
    }
    parts
}

enum LiteralSegment {
    Separator(String),
    Text(String),
}

fn split_literal_delimiters(lit: &str) -> Vec<LiteralSegment> {
    let mut segments = Vec::new();
    let mut cur = String::new();
    let mut cur_is_sep: Option<bool> = None;

    for ch in lit.chars() {
        let is_sep = matches!(ch, '_' | '-' | ' ');
        match cur_is_sep {
            None => {
                cur.push(ch);
                cur_is_sep = Some(is_sep);
            }
            Some(prev) if prev == is_sep => {
                cur.push(ch);
            }
            Some(prev) => {
                if prev {
                    segments.push(LiteralSegment::Separator(std::mem::take(&mut cur)));
                } else {
                    segments.push(LiteralSegment::Text(std::mem::take(&mut cur)));
                }
                cur.push(ch);
                cur_is_sep = Some(is_sep);
            }
        }
    }

    if let Some(is_sep) = cur_is_sep {
        if is_sep {
            segments.push(LiteralSegment::Separator(cur));
        } else {
            segments.push(LiteralSegment::Text(cur));
        }
    }
    segments
}

fn resolve_placeholder(
    raw_name: &str,
    ctx: &NameBuildContext<'_>,
    effective_date: Option<&FieldMatch>,
    orig_stem: &str,
    locked_ext: Option<&str>,
    style: &NamingStyle,
) -> Option<TraceToken> {
    let key = raw_name.to_ascii_lowercase();
    let rule_ref = ctx.rule_id.or(ctx.habit_id).map(ToOwned::to_owned);

    match key.as_str() {
        "date" | "time" => {
            let fm = if key == "time" {
                ctx.fields.capture_time.as_ref()?
            } else {
                effective_date?
            };
            Some(TraceToken {
                token_name: key,
                raw_value: fm.value.clone(),
                rendered_value: fm.value.clone(),
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "year" => {
            let fm = effective_date?;
            let y = fm.value.get(0..4)?.to_string();
            Some(TraceToken {
                token_name: "year".to_string(),
                raw_value: y.clone(),
                rendered_value: y,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "month" => {
            let fm = effective_date?;
            let m = fm.value.get(5..7)?.to_string();
            Some(TraceToken {
                token_name: "month".to_string(),
                raw_value: m.clone(),
                rendered_value: m,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "day" => {
            let fm = effective_date?;
            let d = fm.value.get(8..10)?.to_string();
            Some(TraceToken {
                token_name: "day".to_string(),
                raw_value: d.clone(),
                rendered_value: d,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "vendor" | "sender" => {
            let fm = ctx.fields.vendor_or_sender.as_ref()?;
            let rendered = apply_case_and_delim(&fm.value, style, false);
            Some(TraceToken {
                token_name: key,
                raw_value: fm.value.clone(),
                rendered_value: rendered,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "doc_type" | "category" => {
            let raw = ctx.category.display_label();
            let rendered = apply_case_and_delim(raw, style, false);
            Some(TraceToken {
                token_name: key,
                raw_value: raw.to_string(),
                rendered_value: rendered,
                source: ctx.primary_source,
                matched_snippet: Some(raw.to_string()),
                rule_id: rule_ref,
            })
        }
        "subject" | "title" => {
            let fm = ctx.fields.subject.as_ref()?;
            let rendered = apply_case_and_delim(&fm.value, style, false);
            Some(TraceToken {
                token_name: key,
                raw_value: fm.value.clone(),
                rendered_value: rendered,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "ref" | "reference" => {
            let fm = ctx.fields.reference_id.as_ref()?;
            let rendered = apply_case_and_delim(&fm.value, style, true);
            Some(TraceToken {
                token_name: key,
                raw_value: fm.value.clone(),
                rendered_value: rendered,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "amount" => {
            let fm = ctx.fields.amount_currency.as_ref()?;
            let rendered = apply_case_and_delim(&fm.value, style, true);
            Some(TraceToken {
                token_name: "amount".to_string(),
                raw_value: fm.value.clone(),
                rendered_value: rendered,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "currency" => {
            let iso = ctx.fields.currency_code.as_ref()?;
            Some(TraceToken {
                token_name: "currency".to_string(),
                raw_value: iso.clone(),
                rendered_value: iso.clone(),
                source: ctx
                    .fields
                    .amount_currency
                    .as_ref()
                    .map(|f| f.source)
                    .unwrap_or(EvidenceSource::KnownDocumentPattern),
                matched_snippet: ctx
                    .fields
                    .amount_currency
                    .as_ref()
                    .map(|f| f.raw_match.clone()),
                rule_id: None,
            })
        }
        "camera" => {
            let fm = ctx.fields.camera.as_ref()?;
            let rendered = apply_case_and_delim(&fm.value, style, false);
            Some(TraceToken {
                token_name: "camera".to_string(),
                raw_value: fm.value.clone(),
                rendered_value: rendered,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "origin" => {
            let fm = ctx.fields.origin_host.as_ref()?;
            let rendered = apply_case_and_delim(&fm.value, style, true);
            Some(TraceToken {
                token_name: "origin".to_string(),
                raw_value: fm.value.clone(),
                rendered_value: rendered,
                source: fm.source,
                matched_snippet: Some(fm.raw_match.clone()),
                rule_id: None,
            })
        }
        "original" | "orig_name" | "stem" => {
            let rendered = apply_case_and_delim(orig_stem, style, false);
            Some(TraceToken {
                token_name: key,
                raw_value: orig_stem.to_string(),
                rendered_value: rendered,
                source: EvidenceSource::FileMetadata,
                matched_snippet: Some(orig_stem.to_string()),
                rule_id: None,
            })
        }
        "index" | "counter" => {
            let idx_str = format!("{:02}", ctx.batch_index.saturating_add(1));
            Some(TraceToken {
                token_name: key,
                raw_value: idx_str.clone(),
                rendered_value: idx_str,
                source: EvidenceSource::FileMetadata,
                matched_snippet: Some(format!("batch item #{}", ctx.batch_index + 1)),
                rule_id: rule_ref,
            })
        }
        "ext" => {
            let ext = locked_ext?.trim_start_matches('.');
            if ext.is_empty() {
                None
            } else {
                Some(TraceToken {
                    token_name: "ext".to_string(),
                    raw_value: ext.to_string(),
                    rendered_value: ext.to_string(),
                    source: EvidenceSource::FileMetadata,
                    matched_snippet: Some(ext.to_string()),
                    rule_id: None,
                })
            }
        }
        _ => None,
    }
}

fn apply_case_and_delim(raw: &str, style: &NamingStyle, preserve_code_case: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let joiner = match style.case_style {
        CaseStyle::SnakeCase => "_",
        CaseStyle::KebabCase => "-",
        _ => match style.delimiter {
            DelimiterStyle::Underscore => "_",
            DelimiterStyle::Hyphen => "-",
            DelimiterStyle::Space => " ",
            DelimiterStyle::KeepTemplate => " ",
        },
    };

    let words: Vec<&str> = trimmed
        .split(|c: char| {
            c.is_whitespace()
                || (matches!(
                    style.case_style,
                    CaseStyle::SnakeCase | CaseStyle::KebabCase
                ) && matches!(c, '_' | '-'))
        })
        .filter(|w| !w.is_empty())
        .collect();

    if words.is_empty() {
        return String::new();
    }

    let formatted: Vec<String> = words
        .into_iter()
        .map(|w| {
            if preserve_code_case
                && matches!(style.case_style, CaseStyle::Preserve | CaseStyle::TitleCase)
            {
                return w.to_string();
            }
            match style.case_style {
                CaseStyle::Preserve => w.to_string(),
                CaseStyle::LowerCase | CaseStyle::SnakeCase | CaseStyle::KebabCase => {
                    w.to_lowercase()
                }
                CaseStyle::UpperCase => w.to_uppercase(),
                CaseStyle::TitleCase => {
                    let mut chars = w.chars();
                    match chars.next() {
                        None => String::new(),
                        Some(first) => {
                            let mut s = String::new();
                            for c in first.to_uppercase() {
                                s.push(c);
                            }
                            for c in chars {
                                for lc in c.to_lowercase() {
                                    s.push(lc);
                                }
                            }
                            s
                        }
                    }
                }
            }
        })
        .collect();

    formatted.join(joiner)
}
