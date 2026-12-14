pub use filesmate_worker_api::*;
pub use filesmate_worker_api::{read_frame_sync as read_frame, write_frame_sync as write_frame};

/// Internal error returned by format extractors inside `filesmate-worker`.
#[derive(Debug, Clone)]
pub struct ExtractFailure {
    pub code: WorkerErrorCode,
    pub message: String,
}

impl ExtractFailure {
    pub fn new(code: WorkerErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Truncate `s` cleanly to at most `max_chars` Unicode scalar values, returning `(text, truncated)`.
pub fn truncate_chars(s: &str, max_chars: usize) -> (String, bool) {
    if max_chars == 0 {
        return (String::new(), !s.is_empty());
    }
    let mut iter = s.char_indices();
    match iter.nth(max_chars) {
        Some((byte_idx, _)) => (s[..byte_idx].to_string(), true),
        None => (s.to_string(), false),
    }
}
