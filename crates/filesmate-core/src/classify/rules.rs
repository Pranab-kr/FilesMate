use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use glob::{MatchOptions, Pattern};
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::classify::known_docs::ClassificationInput;
use crate::domain::{AppError, FileCategory, Rule, RuleConditions, RuleDraft, RuleMatchMode};
use crate::safety::is_windows_reserved_stem;
use crate::safety::policy::{has_parent_dir_component, is_absolute_cross_os};

const RULES_SCHEMA_VERSION: u32 = 1;
const MAX_RULE_NAME_LEN: usize = 120;
const MAX_RULE_NESTING_DEPTH: usize = 8;
const MAX_REGEX_SIZE_BYTES: usize = 1 << 20;

/// Canonical versioned envelope stored on disk in `<config_dir>/rules.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesFileEnvelope {
    schema_version: u32,
    rules: Vec<Rule>,
}

/// Detail for one predicate that contributed to a rule match (used in `DecisionTrace`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedPredicate {
    pub predicate: String,
    pub snippet: String,
}

/// Result returned when a rule matches a file.
#[derive(Debug, Clone)]
pub struct RuleMatch {
    pub rule: Rule,
    pub matched_predicates: Vec<MatchedPredicate>,
}

/// Thread-safe, canonically ordered, atomically persisted User Rules store (`rules.json`).
#[derive(Debug)]
pub struct RuleStore {
    path: PathBuf,
    io_lock: Mutex<()>,
}

impl RuleStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            io_lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load all persisted rules in canonical deterministic priority order.
    pub fn list_rules(&self) -> Result<Vec<Rule>, AppError> {
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| AppError::Internal("rule store lock poisoned".into()))?;
        self.load_unlocked()
    }

    /// Validate and insert or update a rule, persisting canonically and atomically to `rules.json`.
    pub fn upsert_rule(&self, draft: RuleDraft) -> Result<Rule, AppError> {
        validate_rule_draft(&draft)?;
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| AppError::Internal("rule store lock poisoned".into()))?;

        let mut rules = self.load_unlocked()?;
        let now = Utc::now().to_rfc3339();

        let requested_id = draft
            .rule_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let saved_rule = if let Some(ref existing_id) = requested_id
            && let Some(existing) = rules.iter_mut().find(|r| r.rule_id == *existing_id)
        {
            existing.name = draft.name.trim().to_string();
            existing.description = draft
                .description
                .map(|d| d.trim().to_string())
                .filter(|d| !d.is_empty());
            existing.enabled = draft.enabled;
            if let Some(p) = draft.priority {
                existing.priority = p;
            }
            existing.conditions = normalize_conditions(draft.conditions);
            existing.action = normalize_action(draft.action);
            existing.updated_at = now;
            existing.clone()
        } else {
            let next_priority = draft.priority.unwrap_or_else(|| {
                rules
                    .iter()
                    .map(|r| r.priority)
                    .max()
                    .map(|m| m.saturating_add(1))
                    .unwrap_or(0)
            });
            let rule_id = requested_id.unwrap_or_else(|| Uuid::now_v7().hyphenated().to_string());
            let rule = Rule {
                rule_id,
                name: draft.name.trim().to_string(),
                description: draft
                    .description
                    .map(|d| d.trim().to_string())
                    .filter(|d| !d.is_empty()),
                enabled: draft.enabled,
                priority: next_priority,
                conditions: normalize_conditions(draft.conditions),
                action: normalize_action(draft.action),
                created_at: now.clone(),
                updated_at: now,
            };
            rules.push(rule.clone());
            rule
        };

        sort_rules_canonically(&mut rules);
        self.save_atomic_unlocked(&rules)?;
        Ok(saved_rule)
    }

    /// Delete a rule by ID, persisting atomically. Returns `true` if a rule was removed.
    pub fn delete_rule(&self, rule_id: &str) -> Result<bool, AppError> {
        let trimmed = rule_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::ValidationError(
                "ruleId must not be empty".to_string(),
            ));
        }

        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| AppError::Internal("rule store lock poisoned".into()))?;
        let mut rules = self.load_unlocked()?;
        let before = rules.len();
        rules.retain(|r| r.rule_id != trimmed);
        let deleted = rules.len() != before;
        if deleted {
            // Re-compact canonical priority indices after deletion.
            for (idx, rule) in rules.iter_mut().enumerate() {
                rule.priority = idx as i32;
            }
            self.save_atomic_unlocked(&rules)?;
        }
        Ok(deleted)
    }

    /// Reorder all existing rules deterministically according to `ordered_rule_ids`.
    /// Rejects duplicate, unknown, or missing rule IDs fail-closed.
    pub fn reorder_rules(&self, ordered_rule_ids: &[String]) -> Result<Vec<Rule>, AppError> {
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| AppError::Internal("rule store lock poisoned".into()))?;
        let existing = self.load_unlocked()?;

        let mut seen = HashSet::with_capacity(ordered_rule_ids.len());
        let mut by_id: HashMap<String, Rule> = existing
            .into_iter()
            .map(|r| (r.rule_id.clone(), r))
            .collect();

        if ordered_rule_ids.len() != by_id.len() {
            return Err(AppError::ValidationError(format!(
                "orderedRuleIds length ({}) must match existing rule count ({})",
                ordered_rule_ids.len(),
                by_id.len()
            )));
        }

        let now = Utc::now().to_rfc3339();
        let mut reordered = Vec::with_capacity(ordered_rule_ids.len());
        for (idx, raw_id) in ordered_rule_ids.iter().enumerate() {
            let id = raw_id.trim();
            if !seen.insert(id.to_string()) {
                return Err(AppError::ValidationError(format!(
                    "duplicate ruleId '{id}' in orderedRuleIds"
                )));
            }
            let Some(mut rule) = by_id.remove(id) else {
                return Err(AppError::ValidationError(format!(
                    "unknown ruleId '{id}' in orderedRuleIds"
                )));
            };
            rule.priority = idx as i32;
            rule.updated_at = now.clone();
            reordered.push(rule);
        }

        self.save_atomic_unlocked(&reordered)?;
        Ok(reordered)
    }

    fn load_unlocked(&self) -> Result<Vec<Rule>, AppError> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&self.path)?;
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }

        // Canonical versioned envelope first, with graceful compatibility for a bare array.
        let mut rules = if let Ok(env) = serde_json::from_str::<RulesFileEnvelope>(&raw) {
            if env.schema_version != RULES_SCHEMA_VERSION {
                return Err(AppError::ValidationError(format!(
                    "unsupported rules.json schemaVersion {}",
                    env.schema_version
                )));
            }
            env.rules
        } else {
            serde_json::from_str::<Vec<Rule>>(&raw).map_err(|err| {
                AppError::ValidationError(format!(
                    "invalid rules.json at {}: {err}",
                    self.path.display()
                ))
            })?
        };

        sort_rules_canonically(&mut rules);
        Ok(rules)
    }

    fn save_atomic_unlocked(&self, rules: &[Rule]) -> Result<(), AppError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let parent_dir = self
            .path
            .parent()
            .ok_or_else(|| AppError::Internal("rules.json path has no parent directory".into()))?;

        let envelope = RulesFileEnvelope {
            schema_version: RULES_SCHEMA_VERSION,
            rules: rules.to_vec(),
        };
        let json = serde_json::to_string_pretty(&envelope)?;
        let tmp_path = parent_dir.join(format!(".rules-{}.tmp", Uuid::now_v7()));

        let write_result = (|| -> Result<(), AppError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, &self.path)?;
            #[cfg(unix)]
            {
                if let Ok(dir_handle) = fs::File::open(parent_dir) {
                    let _ = dir_handle.sync_all();
                }
            }
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }
}

/// Deterministic canonical ordering: ascending `priority`, tie-broken by `created_at` and `rule_id`.
pub fn sort_rules_canonically(rules: &mut [Rule]) {
    rules.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });
}

/// Validate a `RuleDraft` before saving or dry-run testing.
pub fn validate_rule_draft(draft: &RuleDraft) -> Result<(), AppError> {
    let name = draft.name.trim();
    if name.is_empty() {
        return Err(AppError::ValidationError(
            "rule name must not be empty".to_string(),
        ));
    }
    if name.len() > MAX_RULE_NAME_LEN {
        return Err(AppError::ValidationError(format!(
            "rule name exceeds maximum length of {MAX_RULE_NAME_LEN} bytes"
        )));
    }
    if let Some(ref id) = draft.rule_id {
        let trimmed = id.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.chars().any(|c| c.is_control())
        {
            return Err(AppError::ValidationError(
                "ruleId must be non-empty and contain no path separators or control characters"
                    .to_string(),
            ));
        }
    }

    if draft.conditions.is_empty() {
        return Err(AppError::ValidationError(
            "rule must define at least one match condition".to_string(),
        ));
    }
    validate_conditions(&draft.conditions, 0)?;
    validate_target_folder_template(&draft.action.target_folder_template)?;
    if let Some(ref rename_tpl) = draft.action.rename_template {
        validate_rename_template(rename_tpl)?;
    }

    Ok(())
}

// Compare in thousandths, never a floating point conversion or an FX rate.
pub(crate) fn money(value: &str) -> Option<(&str, u64)> {
    let (iso, number) = value.split_once(' ')?;
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if iso.len() != 3
        || !iso.bytes().all(|c| c.is_ascii_uppercase())
        || whole.is_empty()
        || fraction.len() > 3
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((iso, format!("{whole}{fraction:0<3}").parse().ok()?))
}

fn validate_conditions(cond: &RuleConditions, depth: usize) -> Result<(), AppError> {
    if cond
        .amount_over
        .as_deref()
        .is_some_and(|s| money(s).is_none())
    {
        return Err(AppError::ValidationError(
            "Use a currency code and amount, e.g. USD 100.00".into(),
        ));
    }
    if depth > MAX_RULE_NESTING_DEPTH {
        return Err(AppError::ValidationError(format!(
            "rule condition nesting exceeds maximum depth of {MAX_RULE_NESTING_DEPTH}"
        )));
    }
    if cond.is_empty() {
        return Err(AppError::ValidationError(
            "nested rule condition group must not be empty".to_string(),
        ));
    }

    // Reject predicates that normalization would remove, even inside AND groups.
    if cond
        .ext_in
        .iter()
        .chain(&cond.origin_host_suffix)
        .any(|s| s.trim().trim_start_matches('.').trim().is_empty())
        || cond
            .text_contains_any
            .iter()
            .chain(&cond.text_contains_all)
            .chain(&cond.filename_glob)
            .chain(&cond.filename_regex)
            .chain(&cond.path_glob)
            .any(|s| s.trim().is_empty())
    {
        return Err(AppError::ValidationError(
            "rule predicates must not be blank".into(),
        ));
    }
    if let Some(ref glob_str) = cond.filename_glob {
        let trimmed = glob_str.trim();
        if !trimmed.is_empty() {
            Pattern::new(trimmed).map_err(|err| {
                AppError::ValidationError(format!("invalid filenameGlob '{trimmed}': {err}"))
            })?;
        }
    }
    if let Some(ref path_glob) = cond.path_glob {
        let trimmed = path_glob.trim();
        if !trimmed.is_empty() {
            Pattern::new(trimmed).map_err(|err| {
                AppError::ValidationError(format!("invalid pathGlob '{trimmed}': {err}"))
            })?;
        }
    }
    if let Some(ref regex_str) = cond.filename_regex {
        let trimmed = regex_str.trim();
        if !trimmed.is_empty() {
            RegexBuilder::new(trimmed)
                .size_limit(MAX_REGEX_SIZE_BYTES)
                .dfa_size_limit(MAX_REGEX_SIZE_BYTES)
                .build()
                .map_err(|err| {
                    AppError::ValidationError(format!("invalid filenameRegex '{trimmed}': {err}"))
                })?;
        }
    }
    if let (Some(min), Some(max)) = (cond.min_size_bytes, cond.max_size_bytes)
        && min > max
    {
        return Err(AppError::ValidationError(format!(
            "minSizeBytes ({min}) cannot exceed maxSizeBytes ({max})"
        )));
    }

    for child in &cond.all_of {
        validate_conditions(child, depth + 1)?;
    }
    for child in &cond.any_of {
        validate_conditions(child, depth + 1)?;
    }
    Ok(())
}

/// Validate a rule's `targetFolderTemplate` to block path traversal, absolute paths,
/// hidden dot-directories, and Windows reserved device names at save/test time.
pub fn validate_target_folder_template(template: &str) -> Result<(), AppError> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(AppError::ValidationError(
            "targetFolderTemplate must not contain control characters".to_string(),
        ));
    }
    if is_absolute_cross_os(trimmed)
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains(':')
    {
        return Err(AppError::ValidationError(
            "targetFolderTemplate must be a relative subfolder template inside the watched root"
                .to_string(),
        ));
    }
    if has_parent_dir_component(trimmed) {
        return Err(AppError::ValidationError(
            "targetFolderTemplate must not contain '..' path traversal components".to_string(),
        ));
    }

    for seg in trimmed.split(['/', '\\']) {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        if s == "." || s == ".." {
            return Err(AppError::ValidationError(
                "targetFolderTemplate must not contain '.' or '..' segments".to_string(),
            ));
        }
        if s.starts_with('.') {
            return Err(AppError::ValidationError(format!(
                "targetFolderTemplate segment '{s}' must not start with '.' (hidden directory)"
            )));
        }
        if is_windows_reserved_stem(s) {
            return Err(AppError::ValidationError(format!(
                "targetFolderTemplate segment '{s}' is a reserved Windows device name"
            )));
        }
    }

    Ok(())
}

/// Validate a rename template (must remain a single filename, never a path with separators).
pub fn validate_rename_template(template: &str) -> Result<(), AppError> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err(AppError::ValidationError(
            "rename template must not be empty".to_string(),
        ));
    }
    if trimmed.len() > 512 {
        return Err(AppError::ValidationError(
            "rename template exceeds maximum length of 512 bytes".to_string(),
        ));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || has_parent_dir_component(trimmed) {
        return Err(AppError::ValidationError(
            "rename template must not contain path separators or '..' traversal".to_string(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(AppError::ValidationError(
            "rename template must not contain control characters".to_string(),
        ));
    }
    Ok(())
}

fn normalize_conditions(mut cond: RuleConditions) -> RuleConditions {
    cond.ext_in = cond
        .ext_in
        .into_iter()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    cond.filename_glob = cond
        .filename_glob
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    cond.path_glob = cond
        .path_glob
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    cond.filename_regex = cond
        .filename_regex
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    cond.origin_host_suffix = cond
        .origin_host_suffix
        .into_iter()
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    cond.text_contains_any = cond
        .text_contains_any
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    cond.text_contains_all = cond
        .text_contains_all
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    cond.all_of = cond.all_of.into_iter().map(normalize_conditions).collect();
    cond.any_of = cond.any_of.into_iter().map(normalize_conditions).collect();
    cond
}

fn normalize_action(mut action: crate::domain::RuleAction) -> crate::domain::RuleAction {
    action.target_folder_template = action.target_folder_template.trim().replace('\\', "/");
    action.rename_template = action
        .rename_template
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    action
}

/// Construct a temporary `Rule` from a validated `RuleDraft` for dry-run folder testing.
pub fn draft_to_preview_rule(draft: &RuleDraft) -> Result<Rule, AppError> {
    validate_rule_draft(draft)?;
    let now = Utc::now().to_rfc3339();
    Ok(Rule {
        rule_id: draft
            .rule_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "draft-preview".to_string()),
        name: draft.name.trim().to_string(),
        description: draft.description.clone(),
        enabled: true,
        priority: draft.priority.unwrap_or(0),
        conditions: normalize_conditions(draft.conditions.clone()),
        action: normalize_action(draft.action.clone()),
        created_at: now.clone(),
        updated_at: now,
    })
}

/// Evaluate priority-ordered rules against an input file and candidate category.
/// Returns the FIRST enabled rule that matches.
pub fn evaluate_rules(
    rules: &[Rule],
    input: &ClassificationInput<'_>,
    candidate_category: FileCategory,
) -> Option<RuleMatch> {
    let mut ordered: Vec<&Rule> = rules.iter().filter(|r| r.enabled).collect();
    ordered.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });

    for rule in ordered {
        if let Some(predicates) = match_conditions(&rule.conditions, input, candidate_category, 0) {
            return Some(RuleMatch {
                rule: rule.clone(),
                matched_predicates: predicates,
            });
        }
    }
    None
}

/// Evaluate a single rule (regardless of `enabled`) for dry-run rule testing.
pub fn evaluate_single_rule(
    rule: &Rule,
    input: &ClassificationInput<'_>,
    candidate_category: FileCategory,
) -> Option<RuleMatch> {
    match_conditions(&rule.conditions, input, candidate_category, 0).map(|predicates| RuleMatch {
        rule: rule.clone(),
        matched_predicates: predicates,
    })
}

fn match_conditions(
    cond: &RuleConditions,
    input: &ClassificationInput<'_>,
    candidate_category: FileCategory,
    depth: usize,
) -> Option<Vec<MatchedPredicate>> {
    if depth > MAX_RULE_NESTING_DEPTH || cond.is_empty() {
        return None;
    }

    let match_opts = MatchOptions {
        case_sensitive: false,
        require_literal_separator: false,
        require_literal_leading_dot: false,
    };

    let mut checks: Vec<(bool, Option<MatchedPredicate>)> = Vec::new();
    let text_lower = input.extraction.text.to_ascii_lowercase();

    // 1. ext_in
    if !cond.ext_in.is_empty() {
        let matched_ext = input.extension.as_deref().and_then(|file_ext| {
            cond.ext_in.iter().find(|allowed| {
                let norm = allowed.trim().trim_start_matches('.').to_ascii_lowercase();
                file_ext.eq_ignore_ascii_case(&norm)
            })
        });
        checks.push((
            matched_ext.is_some(),
            matched_ext.map(|e| MatchedPredicate {
                predicate: "extIn".to_string(),
                snippet: format!(".{}", e.trim_start_matches('.')),
            }),
        ));
    }

    // 2. filename_glob
    if let Some(ref glob_str) = cond.filename_glob
        && !glob_str.trim().is_empty()
    {
        let ok = Pattern::new(glob_str.trim())
            .map(|p| p.matches_with(input.filename, match_opts))
            .unwrap_or(false);
        checks.push((
            ok,
            ok.then(|| MatchedPredicate {
                predicate: "filenameGlob".to_string(),
                snippet: format!("{} ~ {}", input.filename, glob_str.trim()),
            }),
        ));
    }

    // 3. path_glob (normalized with forward slashes for cross-OS consistency)
    if let Some(ref path_glob) = cond.path_glob
        && !path_glob.trim().is_empty()
    {
        let full_norm = input.path.to_string_lossy().replace('\\', "/");
        let rel_norm = input
            .relative_path
            .map(|p| p.replace('\\', "/"))
            .unwrap_or_else(|| input.filename.to_string());
        let ok = Pattern::new(path_glob.trim())
            .map(|p| {
                p.matches_with(&rel_norm, match_opts) || p.matches_with(&full_norm, match_opts)
            })
            .unwrap_or(false);
        checks.push((
            ok,
            ok.then(|| MatchedPredicate {
                predicate: "pathGlob".to_string(),
                snippet: format!("{rel_norm} ~ {}", path_glob.trim()),
            }),
        ));
    }

    // 4. filename_regex
    if let Some(ref regex_str) = cond.filename_regex
        && !regex_str.trim().is_empty()
    {
        let matched = RegexBuilder::new(regex_str.trim())
            .size_limit(MAX_REGEX_SIZE_BYTES)
            .dfa_size_limit(MAX_REGEX_SIZE_BYTES)
            .build()
            .ok()
            .and_then(|re| re.find(input.filename))
            .map(|m| m.as_str().to_string());
        checks.push((
            matched.is_some(),
            matched.map(|m| MatchedPredicate {
                predicate: "filenameRegex".to_string(),
                snippet: m,
            }),
        ));
    }

    // 5. origin_host_suffix (exact host or dot-boundary subdomain match!)
    if !cond.origin_host_suffix.is_empty() {
        let host_opt = input
            .metadata_value("origin_host")
            .map(|h| h.to_ascii_lowercase());
        let matched = host_opt.and_then(|host| {
            cond.origin_host_suffix.iter().find_map(|suffix| {
                let norm = suffix.trim().trim_start_matches('.').to_ascii_lowercase();
                if !norm.is_empty() && (host == norm || host.ends_with(&format!(".{norm}"))) {
                    Some(host.clone())
                } else {
                    None
                }
            })
        });
        checks.push((
            matched.is_some(),
            matched.map(|h| MatchedPredicate {
                predicate: "originHostSuffix".to_string(),
                snippet: h,
            }),
        ));
    }

    // 6. text_contains_any
    if !cond.text_contains_any.is_empty() {
        let matched = cond.text_contains_any.iter().find(|needle| {
            let n = needle.trim().to_ascii_lowercase();
            !n.is_empty() && text_lower.contains(&n)
        });
        checks.push((
            matched.is_some(),
            matched.map(|m| MatchedPredicate {
                predicate: "textContainsAny".to_string(),
                snippet: m.clone(),
            }),
        ));
    }

    // 7. text_contains_all
    if !cond.text_contains_all.is_empty() {
        let all_ok = cond.text_contains_all.iter().all(|needle| {
            let n = needle.trim().to_ascii_lowercase();
            !n.is_empty() && text_lower.contains(&n)
        });
        checks.push((
            all_ok,
            all_ok.then(|| MatchedPredicate {
                predicate: "textContainsAll".to_string(),
                snippet: cond.text_contains_all.join(" & "),
            }),
        ));
    }

    if let Some(limit) = &cond.amount_over {
        let amount = super::analyze_known_document(input).fields.amount_currency;
        let matched = amount.filter(|field| {
            money(&field.value)
                .zip(money(limit))
                .is_some_and(|((iso, n), (requested, min))| iso == requested && n > min)
        });
        checks.push((
            matched.is_some(),
            matched.map(|f| MatchedPredicate {
                predicate: "amountOver".into(),
                snippet: f.raw_match,
            }),
        ));
    }
    // 8. category_is
    if let Some(expected_cat) = cond.category_is {
        let ok = candidate_category == expected_cat;
        checks.push((
            ok,
            ok.then(|| MatchedPredicate {
                predicate: "categoryIs".to_string(),
                snippet: expected_cat.display_label().to_string(),
            }),
        ));
    }

    // 9. min_size_bytes
    if let Some(min_sz) = cond.min_size_bytes {
        let ok = input.file_size >= min_sz;
        checks.push((
            ok,
            ok.then(|| MatchedPredicate {
                predicate: "minSizeBytes".to_string(),
                snippet: format!("{} >= {}", input.file_size, min_sz),
            }),
        ));
    }

    // 10. max_size_bytes
    if let Some(max_sz) = cond.max_size_bytes {
        let ok = input.file_size <= max_sz;
        checks.push((
            ok,
            ok.then(|| MatchedPredicate {
                predicate: "maxSizeBytes".to_string(),
                snippet: format!("{} <= {}", input.file_size, max_sz),
            }),
        ));
    }

    // 11. metadata_equals (case-insensitive exact value match per key)
    if !cond.metadata_equals.is_empty() {
        let mut matched_pairs = Vec::new();
        let all_eq = cond.metadata_equals.iter().all(|(k, expected)| {
            if let Some(actual) = input.metadata_value(k)
                && actual.eq_ignore_ascii_case(expected.trim())
            {
                matched_pairs.push(format!("{k}={actual}"));
                true
            } else {
                false
            }
        });
        checks.push((
            all_eq,
            all_eq.then(|| MatchedPredicate {
                predicate: "metadataEquals".to_string(),
                snippet: matched_pairs.join(", "),
            }),
        ));
    }

    // 12. metadata_contains (case-insensitive substring match per key)
    if !cond.metadata_contains.is_empty() {
        let mut matched_pairs = Vec::new();
        let all_sub = cond.metadata_contains.iter().all(|(k, needle)| {
            let needle_lower = needle.trim().to_ascii_lowercase();
            if !needle_lower.is_empty()
                && let Some(actual) = input.metadata_value(k)
                && actual.to_ascii_lowercase().contains(&needle_lower)
            {
                matched_pairs.push(format!("{k}~{actual}"));
                true
            } else {
                false
            }
        });
        checks.push((
            all_sub,
            all_sub.then(|| MatchedPredicate {
                predicate: "metadataContains".to_string(),
                snippet: matched_pairs.join(", "),
            }),
        ));
    }

    // 13. Nested all_of (AND group)
    if !cond.all_of.is_empty() {
        let mut collected = Vec::new();
        let mut all_matched = true;
        for child in &cond.all_of {
            if let Some(sub) = match_conditions(child, input, candidate_category, depth + 1) {
                collected.extend(sub);
            } else {
                all_matched = false;
                break;
            }
        }
        checks.push((
            all_matched,
            all_matched.then(|| MatchedPredicate {
                predicate: "allOf".to_string(),
                snippet: collected
                    .iter()
                    .map(|p| format!("{}:{}", p.predicate, p.snippet))
                    .collect::<Vec<_>>()
                    .join(" AND "),
            }),
        ));
    }

    // 14. Nested any_of (OR group)
    if !cond.any_of.is_empty() {
        let mut first_match: Option<Vec<MatchedPredicate>> = None;
        for child in &cond.any_of {
            if let Some(sub) = match_conditions(child, input, candidate_category, depth + 1) {
                first_match = Some(sub);
                break;
            }
        }
        checks.push((
            first_match.is_some(),
            first_match.map(|sub| MatchedPredicate {
                predicate: "anyOf".to_string(),
                snippet: sub
                    .iter()
                    .map(|p| format!("{}:{}", p.predicate, p.snippet))
                    .collect::<Vec<_>>()
                    .join(" OR "),
            }),
        ));
    }

    if checks.is_empty() {
        return None;
    }

    let matched = match cond.match_mode {
        RuleMatchMode::All => checks.iter().all(|(ok, _)| *ok),
        RuleMatchMode::Any => checks.iter().any(|(ok, _)| *ok),
    };

    if matched {
        Some(
            checks
                .into_iter()
                .filter_map(|(ok, pred)| if ok { pred } else { None })
                .collect(),
        )
    } else {
        None
    }
}
