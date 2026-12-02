use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use lc_runtime::{Paths, ProgressSink};
use lc_types::maintenance::{BackupInfo, BackupScope};
use lc_types::{AppError, AppResult, ErrorCode, InstanceId};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use super::{exists, invalid, relative, safe};

const MAX_ENTRIES: usize = 200_000;
const MAX_BYTES: u64 = 100 * 1024 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 64 * 1024 * 1024;

fn verify_written(
    path: &Path,
    expected_bytes: u64,
    expected_hash: &str,
    sink: &dyn ProgressSink,
) -> AppResult<()> {
    safe(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() != expected_bytes {
        return Err(AppError::new(
            ErrorCode::HashMismatch,
            "backup copy read-back size mismatch",
        ));
    }
    let mut file = File::open(path)?;
    let mut hash = Sha1::new();
    let mut count = 0u64;
    let mut buf = [0u8; 128 * 1024];
    loop {
        sink.check_cancelled()?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > expected_bytes {
            return Err(AppError::new(
                ErrorCode::HashMismatch,
                "backup copy changed during verification",
            ));
        }
        hash.update(&buf[..n]);
    }
    safe(path)?;
    if count != expected_bytes || hex::encode(hash.finalize()) != expected_hash {
        return Err(AppError::new(
            ErrorCode::HashMismatch,
            "backup copy read-back checksum mismatch",
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
struct Entry {
    path: PathBuf,
    directory: bool,
    bytes: u64,
    sha1: String,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    instance: InstanceId,
    info: BackupInfo,
    entries: Vec<Entry>,
}

fn roots(scope: BackupScope) -> &'static [&'static str] {
    match scope {
        BackupScope::Assembly => &[
            "minecraft/mods",
            "minecraft/config",
            "minecraft/resourcepacks",
            "minecraft/shaderpacks",
            "content-index.json",
            "content-pins.json",
        ],
        BackupScope::Worlds => &["minecraft/saves"],
    }
}

fn allowed(path: &Path, scope: BackupScope) -> bool {
    roots(scope).iter().any(|root| path.starts_with(root))
}

fn copy_tree(
    source: &Path,
    target: &Path,
    rel: &Path,
    entries: &mut Vec<Entry>,
    bytes: &mut u64,
    sink: &dyn ProgressSink,
) -> AppResult<()> {
    sink.check_cancelled()?;
    if rel.components().count() > 128 {
        return Err(invalid("backup directory depth limit exceeded"));
    }
    safe(source)?;
    safe(target)?;
    if entries.len() >= MAX_ENTRIES {
        return Err(invalid("backup entry limit exceeded"));
    }
    let meta = fs::symlink_metadata(source)?;
    if meta.is_dir() {
        fs::create_dir_all(target)?;
        entries.push(Entry {
            path: rel.into(),
            directory: true,
            bytes: 0,
            sha1: String::new(),
        });
        let mut children = fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
        children.sort_by_key(|e| e.file_name());
        for child in children {
            copy_tree(
                &child.path(),
                &target.join(child.file_name()),
                &rel.join(child.file_name()),
                entries,
                bytes,
                sink,
            )?;
        }
    } else if meta.is_file() {
        *bytes = bytes
            .checked_add(meta.len())
            .ok_or_else(|| invalid("backup size overflow"))?;
        if *bytes > MAX_BYTES {
            return Err(invalid("backup byte limit exceeded"));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut input = File::open(source)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        let mut hash = Sha1::new();
        let mut count = 0u64;
        let mut buf = [0u8; 128 * 1024];
        loop {
            sink.check_cancelled()?;
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            if count > meta.len() {
                return Err(invalid("source changed during backup"));
            }
            output.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
        }
        output.sync_all()?;
        let after = fs::symlink_metadata(source)?;
        safe(source)?;
        if count != meta.len()
            || after.len() != meta.len()
            || after.modified()? != meta.modified()?
        {
            return Err(invalid("source changed during backup"));
        }
        let checksum = hex::encode(hash.finalize());
        verify_written(target, count, &checksum, sink)?;
        entries.push(Entry {
            path: rel.into(),
            directory: false,
            bytes: count,
            sha1: checksum,
        });
        sink.progress(*bytes, None, "stages.backup");
    } else {
        return Err(invalid("unsupported backup file type"));
    }
    Ok(())
}

fn read_manifest(dir: &Path, id: InstanceId, backup_id: &str) -> AppResult<Manifest> {
    safe(dir)?;
    let path = dir.join("manifest.json");
    safe(&path)?;
    if fs::metadata(&path)?.len() > MANIFEST_LIMIT {
        return Err(invalid("backup manifest too large"));
    }
    let m: Manifest =
        serde_json::from_slice(&fs::read(path)?).map_err(|_| invalid("invalid backup manifest"))?;
    if m.version != 1 || m.instance != id || m.info.id != backup_id || m.entries.len() > MAX_ENTRIES
    {
        return Err(invalid("backup identity mismatch"));
    }
    let mut seen = std::collections::HashSet::new();
    let mut bytes = 0u64;
    let mut files = 0u64;
    for e in &m.entries {
        relative(&e.path)?;
        if !allowed(&e.path, m.info.scope) || !seen.insert(e.path.clone()) {
            return Err(invalid("backup contains unexpected paths"));
        }
        if e.directory {
            if e.bytes != 0 || !e.sha1.is_empty() {
                return Err(invalid("invalid backup directory"));
            }
        } else {
            bytes = bytes
                .checked_add(e.bytes)
                .ok_or_else(|| invalid("backup size overflow"))?;
            files += 1;
            if e.sha1.len() != 40 {
                return Err(invalid("invalid backup checksum"));
            }
        }
    }
    if bytes > MAX_BYTES || bytes != m.info.bytes || files != m.info.files {
        return Err(invalid("backup totals mismatch"));
    }
    Ok(m)
}

fn backup_dir(paths: &Paths, id: InstanceId, backup_id: &str) -> AppResult<PathBuf> {
    let uuid = uuid::Uuid::parse_str(backup_id).map_err(|_| invalid("invalid backup id"))?;
    if uuid.to_string() != backup_id {
        return Err(invalid("noncanonical backup id"));
    }
    let path = paths.backups().join(id.to_string()).join(backup_id);
    safe(&path)?;
    Ok(path)
}

/// Lists completed restore points. Incomplete staging directories are never exposed.
pub fn backup_list(paths: &Paths, id: InstanceId) -> AppResult<Vec<BackupInfo>> {
    let base = paths.backups().join(id.to_string());
    if !exists(&base)? {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for item in fs::read_dir(base)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if let Ok(dir) = backup_dir(paths, id, &name) {
            if let Ok(manifest) = read_manifest(&dir, id, &name) {
                result.push(manifest.info);
            }
        }
    }
    result.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(result)
}

/// Copies a scope into a new immutable restore point; worlds and assembly never overlap.
pub fn backup_create(
    paths: &Paths,
    id: InstanceId,
    scope: BackupScope,
    sink: &dyn ProgressSink,
) -> AppResult<BackupInfo> {
    let backup_id = uuid::Uuid::new_v4().to_string();
    let dest = backup_dir(paths, id, &backup_id)?;
    let stage = dest.with_file_name(format!(".partial-{backup_id}"));
    safe(&stage)?;
    fs::create_dir_all(stage.join("data"))?;
    let result = (|| {
        let mut entries = Vec::new();
        let mut bytes = 0;
        for root in roots(scope) {
            let source = paths.instance(id).join(root);
            if exists(&source)? {
                copy_tree(
                    &source,
                    &stage.join("data").join(root),
                    Path::new(root),
                    &mut entries,
                    &mut bytes,
                    sink,
                )?;
            }
        }
        sink.check_cancelled()?;
        let info = BackupInfo {
            id: backup_id,
            created_at: chrono::Utc::now().to_rfc3339(),
            scope,
            files: entries.iter().filter(|e| !e.directory).count() as u64,
            bytes,
        };
        let manifest = Manifest {
            version: 1,
            instance: id,
            info: info.clone(),
            entries,
        };
        let data = serde_json::to_vec(&manifest).map_err(|_| invalid("cannot serialize backup"))?;
        if data.len() as u64 > MANIFEST_LIMIT {
            return Err(invalid("backup manifest too large"));
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stage.join("manifest.json"))?;
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        safe(&stage)?;
        fs::rename(&stage, &dest)
            .map_err(|e| AppError::from(e).detail("operation", "publishBackup"))?;
        Ok(info)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    result
}

/// Verifies a snapshot before replacing its scope, retaining an automatic pre-restore backup.
/// Rename failure rolls already moved roots back; rollback data is retained if rollback fails.
pub fn backup_restore(
    paths: &Paths,
    id: InstanceId,
    backup_id: &str,
    sink: &dyn ProgressSink,
) -> AppResult<()> {
    restore_with_hook(paths, id, backup_id, sink, |_| Ok(()))
}

fn restore_with_hook(
    paths: &Paths,
    id: InstanceId,
    backup_id: &str,
    sink: &dyn ProgressSink,
    mut before_move: impl FnMut(&str) -> AppResult<()>,
) -> AppResult<()> {
    let source = backup_dir(paths, id, backup_id)?;
    let manifest = read_manifest(&source, id, backup_id)?;
    let base = paths.instance(id);
    safe(&base)?;
    let txn = base.join(format!(".restore-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(txn.join("new"))?;
    let stage_result = (|| {
        let mut entries = Vec::new();
        let mut bytes = 0;
        for root in roots(manifest.info.scope) {
            let from = source.join("data").join(root);
            if exists(&from)? {
                copy_tree(
                    &from,
                    &txn.join("new").join(root),
                    Path::new(root),
                    &mut entries,
                    &mut bytes,
                    sink,
                )?;
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let mut expected = manifest.entries;
        expected.sort_by(|a, b| a.path.cmp(&b.path));
        if entries != expected {
            return Err(AppError::new(
                ErrorCode::HashMismatch,
                "backup verification failed",
            ));
        }
        backup_create(paths, id, manifest.info.scope, sink)?;
        sink.check_cancelled()?;
        if let Some(control) = sink.task_control() {
            control.begin_irreversible()?;
        }
        Ok(())
    })();
    if let Err(e) = stage_result {
        let _ = fs::remove_dir_all(&txn);
        return Err(e);
    }
    let mut moved: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    let commit = (|| {
        for root in roots(manifest.info.scope) {
            before_move(root)?;
            let live = base.join(root);
            let old = txn.join("old").join(root);
            let new = txn.join("new").join(root);
            safe(&live)?;
            let had_old = exists(&live)?;
            if had_old {
                if let Some(parent) = old.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::rename(&live, &old)?;
            }
            moved.push((live.clone(), old, false));
            if exists(&new)? {
                if let Some(parent) = live.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::rename(&new, &live)?;
                if let Some(entry) = moved.last_mut() {
                    entry.2 = true;
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = commit {
        let mut rollback_failed = false;
        for (live, old, installed) in moved.into_iter().rev() {
            if installed && remove(&live).is_err() {
                rollback_failed = true;
                continue;
            }
            if old.exists() && fs::rename(&old, &live).is_err() {
                rollback_failed = true;
            }
        }
        if rollback_failed {
            return Err(AppError::new(
                ErrorCode::Io,
                "restore rollback requires recovery; original data retained",
            )
            .detail("recovery", txn.display().to_string()));
        }
        let _ = fs::remove_dir_all(&txn);
        return Err(error);
    }
    // Cleanup failure does not invalidate a committed restore; originals also exist in the safety backup.
    let _ = fs::remove_dir_all(&txn);
    sink.progress(
        manifest.info.bytes,
        Some(manifest.info.bytes),
        "stages.restore",
    );
    Ok(())
}

fn remove(path: &Path) -> AppResult<()> {
    safe(path)?;
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lc_runtime::NullSink;

    fn setup() -> (tempfile::TempDir, Paths, InstanceId) {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path());
        let id = InstanceId::new();
        fs::create_dir_all(paths.instance(id).join("minecraft/mods")).unwrap();
        (temp, paths, id)
    }

    fn put(paths: &Paths, id: InstanceId, rel: &str, data: &[u8]) {
        let path = paths.instance(id).join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    #[test]
    fn assembly_restore_preserves_worlds_and_empty_directories() {
        let (_temp, paths, id) = setup();
        put(&paths, id, "minecraft/mods/one.jar", b"old");
        put(
            &paths,
            id,
            "minecraft/saves/world/level.dat",
            b"world-before",
        );
        fs::create_dir_all(paths.instance(id).join("minecraft/config/empty")).unwrap();
        let sink = NullSink::default();
        let info = backup_create(&paths, id, BackupScope::Assembly, &sink).unwrap();
        assert_eq!(info.files, 1);
        put(&paths, id, "minecraft/mods/one.jar", b"new");
        put(&paths, id, "minecraft/mods/extra.jar", b"extra");
        put(
            &paths,
            id,
            "minecraft/saves/world/level.dat",
            b"world-after",
        );
        backup_restore(&paths, id, &info.id, &sink).unwrap();
        assert_eq!(
            fs::read(paths.instance(id).join("minecraft/mods/one.jar")).unwrap(),
            b"old"
        );
        assert!(!paths.instance(id).join("minecraft/mods/extra.jar").exists());
        assert!(paths.instance(id).join("minecraft/config/empty").is_dir());
        assert_eq!(
            fs::read(paths.instance(id).join("minecraft/saves/world/level.dat")).unwrap(),
            b"world-after"
        );
        assert_eq!(backup_list(&paths, id).unwrap().len(), 2);
    }

    #[test]
    fn corrupted_backup_and_traversal_leave_originals_intact() {
        let (_temp, paths, id) = setup();
        put(&paths, id, "minecraft/mods/one.jar", b"old");
        let sink = NullSink::default();
        let info = backup_create(&paths, id, BackupScope::Assembly, &sink).unwrap();
        let dir = backup_dir(&paths, id, &info.id).unwrap();
        fs::write(dir.join("data/minecraft/mods/one.jar"), b"corrupt").unwrap();
        put(&paths, id, "minecraft/mods/one.jar", b"original");
        assert_eq!(
            backup_restore(&paths, id, &info.id, &sink)
                .unwrap_err()
                .code,
            ErrorCode::HashMismatch
        );
        assert_eq!(
            fs::read(paths.instance(id).join("minecraft/mods/one.jar")).unwrap(),
            b"original"
        );
        assert!(backup_restore(&paths, id, "../escape", &sink).is_err());
    }

    #[test]
    fn failed_commit_rolls_back_all_previously_moved_roots() {
        let (_temp, paths, id) = setup();
        put(&paths, id, "minecraft/mods/one.jar", b"snapshot");
        put(&paths, id, "minecraft/config/options", b"snapshot-config");
        let sink = NullSink::default();
        let info = backup_create(&paths, id, BackupScope::Assembly, &sink).unwrap();
        put(&paths, id, "minecraft/mods/one.jar", b"original");
        put(&paths, id, "minecraft/config/options", b"original-config");
        let result = restore_with_hook(&paths, id, &info.id, &sink, |root| {
            if root == "minecraft/config" {
                Err(AppError::new(ErrorCode::Io, "injected rename failure"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(
            fs::read(paths.instance(id).join("minecraft/mods/one.jar")).unwrap(),
            b"original"
        );
        assert_eq!(
            fs::read(paths.instance(id).join("minecraft/config/options")).unwrap(),
            b"original-config"
        );
    }

    #[test]
    fn forged_manifest_cannot_cross_scope_or_restore_paths() {
        let (_temp, paths, id) = setup();
        put(&paths, id, "minecraft/mods/one.jar", b"old");
        put(
            &paths,
            id,
            "minecraft/saves/world/level.dat",
            b"private-world",
        );
        let sink = NullSink::default();
        let info = backup_create(&paths, id, BackupScope::Assembly, &sink).unwrap();
        let dir = backup_dir(&paths, id, &info.id).unwrap();
        let original = fs::read(dir.join("manifest.json")).unwrap();
        for forged in [
            "../escape",
            "minecraft/saves/world/level.dat",
            "/etc/passwd",
        ] {
            let mut manifest: Manifest = serde_json::from_slice(&original).unwrap();
            manifest.entries[0].path = forged.into();
            fs::write(
                dir.join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            assert!(
                backup_restore(&paths, id, &info.id, &sink).is_err(),
                "{forged}"
            );
            assert_eq!(
                fs::read(paths.instance(id).join("minecraft/mods/one.jar")).unwrap(),
                b"old"
            );
            assert_eq!(
                fs::read(paths.instance(id).join("minecraft/saves/world/level.dat")).unwrap(),
                b"private-world"
            );
        }
    }

    #[test]
    fn read_back_verification_detects_corrupt_target() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("copy");
        fs::write(&path, b"corrupt").unwrap();
        let checksum = hex::encode(Sha1::digest(b"correct"));
        assert_eq!(
            verify_written(&path, 7, &checksum, &NullSink::default())
                .unwrap_err()
                .code,
            ErrorCode::HashMismatch
        );
    }

    #[test]
    fn worlds_scope_never_replaces_assembly() {
        let (_temp, paths, id) = setup();
        put(&paths, id, "minecraft/saves/world/level.dat", b"snapshot");
        let sink = NullSink::default();
        let info = backup_create(&paths, id, BackupScope::Worlds, &sink).unwrap();
        put(&paths, id, "minecraft/saves/world/level.dat", b"changed");
        put(&paths, id, "minecraft/mods/new.jar", b"keep");
        backup_restore(&paths, id, &info.id, &sink).unwrap();
        assert_eq!(
            fs::read(paths.instance(id).join("minecraft/saves/world/level.dat")).unwrap(),
            b"snapshot"
        );
        assert!(paths.instance(id).join("minecraft/mods/new.jar").exists());
    }

    #[test]
    fn cancellation_does_not_publish_partial_backup() {
        let (_temp, paths, id) = setup();
        let sink = NullSink::default();
        sink.cancel_token().cancel();
        assert_eq!(
            backup_create(&paths, id, BackupScope::Assembly, &sink)
                .unwrap_err()
                .code,
            ErrorCode::Cancelled
        );
        assert!(backup_list(&paths, id).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn linked_source_and_snapshot_are_rejected() {
        use std::os::unix::fs::symlink;
        let (_temp, paths, id) = setup();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), b"secret").unwrap();
        symlink(outside.path(), paths.instance(id).join("minecraft/config")).unwrap();
        assert!(backup_create(&paths, id, BackupScope::Assembly, &NullSink::default()).is_err());
        assert_eq!(fs::read(outside.path().join("secret")).unwrap(), b"secret");
    }

    #[cfg(windows)]
    #[test]
    fn junction_source_is_rejected() {
        let (_temp, paths, id) = setup();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), b"secret").unwrap();
        let link = paths.instance(id).join("minecraft/config");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link.to_string_lossy().replace('/', "\\"))
            .arg(outside.path().to_string_lossy().replace('/', "\\"))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(backup_create(&paths, id, BackupScope::Assembly, &NullSink::default()).is_err());
        assert_eq!(fs::read(outside.path().join("secret")).unwrap(), b"secret");
        fs::remove_dir(link).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn junction_snapshot_is_rejected_without_touching_originals() {
        let (_temp, paths, id) = setup();
        put(&paths, id, "minecraft/mods/one.jar", b"original");
        let sink = NullSink::default();
        let info = backup_create(&paths, id, BackupScope::Assembly, &sink).unwrap();
        let snapshot = backup_dir(&paths, id, &info.id)
            .unwrap()
            .join("data/minecraft/mods");
        fs::remove_dir_all(&snapshot).unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), b"secret").unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(snapshot.to_string_lossy().replace('/', "\\"))
            .arg(outside.path().to_string_lossy().replace('/', "\\"))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(backup_restore(&paths, id, &info.id, &sink).is_err());
        assert_eq!(
            fs::read(paths.instance(id).join("minecraft/mods/one.jar")).unwrap(),
            b"original"
        );
        assert_eq!(fs::read(outside.path().join("secret")).unwrap(), b"secret");
        fs::remove_dir(snapshot).unwrap();
    }
}
