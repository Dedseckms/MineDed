//! Persistent, fail-closed version pins for managed instance content.
use std::collections::BTreeSet;
use std::io::Read;

use lc_runtime::Paths;
use lc_types::content::{ContentVersion, InstalledContent};
use lc_types::{AppError, AppResult, ErrorCode, InstanceId};

use crate::index::base_name;
use crate::util::{check_file_name, ensure_no_links, io_err};

const MAX_BYTES: u64 = 256 * 1024;
// Atomic replacement protects readers; serialize the whole read-modify-write
// transaction as separate IPC calls may update different pins concurrently.
static PIN_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Reads validated pinned file names. Invalid or oversized metadata fails closed.
pub async fn list(paths: &Paths, instance: InstanceId) -> AppResult<Vec<String>> {
    let path = paths.instance(instance).join("content-pins.json");
    ensure_no_links(&path)?;
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_err(&path, e)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_err(&path, e))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(AppError::new(
            ErrorCode::InvalidInput,
            "content pins exceed size limit",
        ));
    }
    let names: BTreeSet<String> = serde_json::from_slice(&bytes).map_err(|e| {
        AppError::new(
            ErrorCode::InvalidInput,
            format!("invalid content pins: {e}"),
        )
    })?;
    for name in &names {
        check_file_name(name)?;
    }
    Ok(names.into_iter().collect())
}

/// Changes a pin only for a currently installed file and atomically saves metadata.
pub async fn set(
    paths: &Paths,
    instance: InstanceId,
    file_name: &str,
    pinned: bool,
    installed: &[InstalledContent],
) -> AppResult<()> {
    check_file_name(file_name)?;
    if !installed.iter().any(|f| f.file_name == file_name) {
        return Err(
            AppError::new(ErrorCode::NotFound, "content file not found").detail("file", file_name)
        );
    }
    let _write = PIN_WRITES.lock().await;
    let mut names: BTreeSet<String> = list(paths, instance).await?.into_iter().collect();
    if pinned {
        names.insert(file_name.to_owned());
    } else {
        names.remove(file_name);
    }
    let bytes = serde_json::to_vec(&names).map_err(|e| AppError::internal(e.to_string()))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(AppError::new(
            ErrorCode::InvalidInput,
            "content pins exceed size limit",
        ));
    }
    let path = paths.instance(instance).join("content-pins.json");
    let temp = path.with_extension(format!("{}.tmp", lc_types::TaskId::new()));
    ensure_no_links(&path)?;
    ensure_no_links(&temp)?;
    let result = async {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .await
            .map_err(|e| io_err(&temp, e))?;
        file.write_all(&bytes).await.map_err(|e| io_err(&temp, e))?;
        file.sync_all().await.map_err(|e| io_err(&temp, e))?;
        drop(file);
        ensure_no_links(&path)?;
        tokio::fs::rename(&temp, &path)
            .await
            .map_err(|e| io_err(&path, e))
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    result
}

/// Rejects changes to pinned project identities or overwrites of pinned local files.
pub fn check_versions(
    pins: &[String],
    installed: &[InstalledContent],
    versions: &[ContentVersion],
) -> AppResult<()> {
    for file in installed
        .iter()
        .filter(|file| pins.contains(&file.file_name))
    {
        check_identity(
            &file.file_name,
            file.source,
            file.project_id.as_deref(),
            file.version_id.as_deref(),
            versions,
        )?;
    }
    Ok(())
}

pub(crate) fn check_identity(
    name: &str,
    source: lc_types::content::ContentSourceKind,
    project: Option<&str>,
    version: Option<&str>,
    incoming: &[ContentVersion],
) -> AppResult<()> {
    for next in incoming {
        let same_project = source == next.source && project == Some(next.project_id.as_str());
        let same_version = same_project && version == Some(next.version_id.as_str());
        if (same_project || base_name(name).eq_ignore_ascii_case(base_name(&next.file_name)))
            && !same_version
        {
            return Err(
                AppError::new(ErrorCode::Conflict, "pinned content cannot be replaced")
                    .detail("file", name)
                    .detail("reason", "pinned"),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lc_types::content::{ContentKind, ContentSourceKind};

    fn installed() -> InstalledContent {
        InstalledContent {
            file_name: "old.jar".into(),
            kind: ContentKind::Mod,
            enabled: true,
            source: ContentSourceKind::Modrinth,
            project_id: Some("project".into()),
            version_id: Some("v1".into()),
            slug: None,
            title: None,
            version_number: None,
            update_available: false,
            broken: false,
        }
    }

    fn incoming() -> ContentVersion {
        serde_json::from_value(serde_json::json!({"source":"modrinth","projectId":"project","versionId":"v2",
            "name":"New version","published":"2026-01-01T00:00:00Z","versionNumber":"2","fileName":"new.jar","mcVersions":[],"loaders":[],"dependencies":[],
            "size":10,"sha1":null,"manualDownload":false})).unwrap()
    }

    #[test]
    fn identity_guard_covers_upgrade_dependency_filename_and_source() {
        let pins = vec!["old.jar".into()];
        let files = vec![installed()];
        let mut next = incoming();
        assert_eq!(
            check_versions(&pins, &files, &[next.clone()])
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        next.version_id = "v1".into();
        assert!(check_versions(&pins, &files, &[next.clone()]).is_ok());
        next.source = ContentSourceKind::CurseForge;
        assert!(check_versions(&pins, &files, &[next.clone()]).is_ok());
        next.file_name = "old.jar".into();
        assert!(check_versions(&pins, &files, &[next.clone()]).is_err());
        let mut local = installed();
        local.source = ContentSourceKind::Local;
        local.project_id = None;
        local.version_id = None;
        assert!(check_versions(&pins, &[local], &[next.clone()]).is_err());
        assert!(check_versions(&[], &files, &[next]).is_ok());
    }

    #[tokio::test]
    async fn persistence_unpin_and_path_validation_preserve_worlds() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let id = InstanceId::new();
        std::fs::create_dir_all(paths.instance(id).join("game/saves/world")).unwrap();
        let world = paths.instance(id).join("game/saves/world/level.dat");
        std::fs::write(&world, b"world").unwrap();
        let files = vec![installed()];
        assert!(list(&paths, id).await.unwrap().is_empty());
        set(&paths, id, "old.jar", true, &files).await.unwrap();
        assert_eq!(list(&paths, id).await.unwrap(), vec!["old.jar"]);
        set(&paths, id, "old.jar", true, &files).await.unwrap();
        assert_eq!(list(&paths, id).await.unwrap().len(), 1);
        assert!(set(&paths, id, "../level.dat", true, &files).await.is_err());
        assert!(set(&paths, id, "missing.jar", true, &files).await.is_err());
        set(&paths, id, "old.jar", false, &files).await.unwrap();
        assert!(list(&paths, id).await.unwrap().is_empty());
        assert_eq!(std::fs::read(world).unwrap(), b"world");
    }

    #[test]
    fn concurrent_pin_requests_keep_every_successful_change() {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let id = InstanceId::new();
        std::fs::create_dir_all(paths.instance(id)).unwrap();
        let files: Vec<_> = (0..8)
            .map(|index| InstalledContent {
                file_name: format!("mod-{index}.jar"),
                ..installed()
            })
            .collect();
        let start = Arc::new(Barrier::new(files.len()));
        let writers: Vec<_> = files
            .iter()
            .map(|file| {
                let paths = paths.clone();
                let files = files.clone();
                let name = file.file_name.clone();
                let start = start.clone();
                std::thread::spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    start.wait();
                    runtime
                        .block_on(set(&paths, id, &name, true, &files))
                        .unwrap();
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pinned = runtime.block_on(list(&paths, id)).unwrap();
        let expected: Vec<_> = files.into_iter().map(|file| file.file_name).collect();
        assert_eq!(pinned, expected);
    }

    #[tokio::test]
    async fn corrupt_oversized_and_redirected_metadata_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let id = InstanceId::new();
        std::fs::create_dir_all(paths.instance(id)).unwrap();
        let file = paths.instance(id).join("content-pins.json");
        for bytes in [
            b"invalid".to_vec(),
            b"[\"../escape\"]".to_vec(),
            vec![b' '; MAX_BYTES as usize + 1],
        ] {
            std::fs::write(&file, bytes).unwrap();
            assert!(list(&paths, id).await.is_err());
        }
        let outside = tempfile::tempdir().unwrap();
        let id2 = InstanceId::new();
        crate::util::link_dir(outside.path(), &paths.instance(id2));
        assert!(list(&paths, id2).await.is_err());
        assert!(!outside.path().join("content-pins.json").exists());
    }
}
