pub mod move_exec;
pub mod policy;
pub mod reparse;
pub mod sanitize;
pub mod trash;

pub use move_exec::{
    CollisionStrategy, MoveExecConfig, MoveOutcome, MoveWriteAheadHooks,
    collision_suffix_for_attempt, execute_move_no_clobber, execute_move_no_clobber_under_roots,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use move_exec::{DirNameTestHook, NoopMoveHooks, PathTestHook};
pub use policy::{FileSafety, FileSafetyEnvironment, ValidatedDestAnchor};
pub use reparse::{
    ChildProbe, DirCreateOutcome, DownloadOriginMetadata, ExistingPrefix, FileIdentity, FileStat,
    PinnedDir, PinnedFile, RemoveEmptyDirOutcome, RenameOutcome, SurvivingCopyChecks,
    classify_reparse_tag, parse_zone_identifier_content, sanitize_origin_url,
};
pub use sanitize::{
    MAX_EXTENSION_BYTES, MAX_FILENAME_BYTES, MAX_LINUX_PATH_BYTES, MAX_WINDOWS_PATH_UTF16,
    PathCapMode, SanitizedFilename, apply_collision_suffix, extract_locked_extension,
    is_windows_reserved_stem, revalidate_after_truncation, sanitize_filename,
    sanitize_filename_with_budget, sanitize_os_filename, validate_dest_path,
    validate_dest_path_with_suffix, validate_utf8_filename,
};
pub use trash::trash_file;
