//! Local maintenance. Callers must validate the instance and exclude active game/tasks.
//! All synchronous operations belong on a blocking worker, never the UI runtime.

mod backups;
mod diagnostics;
mod storage;

pub use backups::{backup_create, backup_list, backup_restore};
pub use diagnostics::{diagnose, diagnostics_export};
pub use storage::{storage_clean, storage_scan};

use std::fs::{self, Metadata};
use std::path::{Component, Path};

use lc_types::{AppError, AppResult, ErrorCode};

fn invalid(message: &str) -> AppError {
    AppError::new(ErrorCode::InvalidInput, message)
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

// Inspect every existing ancestor, including the managed root itself. Do not follow junctions.
fn safe(path: &Path) -> AppResult<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) if linked(&meta) => return Err(invalid("linked maintenance path")),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(
                    AppError::from(e).detail("checkedAncestor", ancestor.display().to_string())
                )
            }
        }
    }
    Ok(())
}

fn relative(path: &Path) -> AppResult<()> {
    if path.as_os_str().is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(invalid("invalid maintenance relative path"));
    }
    Ok(())
}

fn exists(path: &Path) -> AppResult<bool> {
    safe(path)?;
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
