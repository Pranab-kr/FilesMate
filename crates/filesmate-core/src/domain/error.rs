use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::records::{SafetyBlockReason, UndoConflict};

#[derive(Debug, Error)]
pub enum AppError {
    #[error("path is protected ({path}): {reason:?}")]
    PathProtected {
        path: String,
        reason: SafetyBlockReason,
    },

    #[error("file or resource not found: {0}")]
    FileNotFound(String),

    #[error("file is locked or unsettled: {0}")]
    FileLocked(String),

    #[error("unable to resolve destination filename collision: {0}")]
    CollisionUnresolved(String),

    #[error("undo conflict: {0:?}")]
    UndoConflict(UndoConflict),

    #[error("filesystem does not support required fail-closed atomic operation: {0}")]
    UnsupportedFilesystem(String),

    #[error("operation requires manual review: {0}")]
    ManualReviewRequired(String),

    #[error("worker timed out: {0}")]
    WorkerTimeout(String),

    #[error("worker crashed: {0}")]
    WorkerCrashed(String),

    #[error("model pack not installed: {0}")]
    ModelNotInstalled(String),

    #[error("insufficient hardware: {0}")]
    InsufficientHardware(String),

    #[error("validation error: {0}")]
    ValidationError(String),

    #[error("operation cancelled")]
    Cancelled,

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    SerdeJson(#[from] serde_json::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

/// Standard Tauri IPC error code taxonomy (ARCHITECTURE.md §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApiErrorCode {
    PathProtected,
    FileNotFound,
    FileLocked,
    CollisionUnresolved,
    UndoConflict,
    UnsupportedFilesystem,
    ManualReviewRequired,
    WorkerTimeout,
    WorkerCrashed,
    ModelNotInstalled,
    InsufficientHardware,
    ValidationError,
    Cancelled,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub code: ApiErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl ApiError {
    pub fn new(code: ApiErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(
        code: ApiErrorCode,
        message: impl Into<String>,
        details: serde_json::Value,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            details: Some(details),
        }
    }
}

impl From<AppError> for ApiError {
    fn from(err: AppError) -> Self {
        let message = err.to_string();
        match err {
            AppError::PathProtected { path, reason } => Self::with_details(
                ApiErrorCode::PathProtected,
                message,
                serde_json::json!({ "path": path, "reason": reason }),
            ),
            AppError::FileNotFound(_) => Self::new(ApiErrorCode::FileNotFound, message),
            AppError::FileLocked(_) => Self::new(ApiErrorCode::FileLocked, message),
            AppError::CollisionUnresolved(_) => {
                Self::new(ApiErrorCode::CollisionUnresolved, message)
            }
            AppError::UndoConflict(conflict) => Self::with_details(
                ApiErrorCode::UndoConflict,
                message,
                serde_json::json!({ "conflict": conflict }),
            ),
            AppError::UnsupportedFilesystem(_) => {
                Self::new(ApiErrorCode::UnsupportedFilesystem, message)
            }
            AppError::ManualReviewRequired(_) => {
                Self::new(ApiErrorCode::ManualReviewRequired, message)
            }
            AppError::WorkerTimeout(_) => Self::new(ApiErrorCode::WorkerTimeout, message),
            AppError::WorkerCrashed(_) => Self::new(ApiErrorCode::WorkerCrashed, message),
            AppError::ModelNotInstalled(_) => Self::new(ApiErrorCode::ModelNotInstalled, message),
            AppError::InsufficientHardware(_) => {
                Self::new(ApiErrorCode::InsufficientHardware, message)
            }
            AppError::ValidationError(_) => Self::new(ApiErrorCode::ValidationError, message),
            AppError::Cancelled => Self::new(ApiErrorCode::Cancelled, message),
            AppError::Sqlite(_)
            | AppError::Io(_)
            | AppError::SerdeJson(_)
            | AppError::Internal(_) => Self::new(ApiErrorCode::Internal, message),
        }
    }
}
