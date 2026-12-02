use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use lc_runtime::{Paths, ProgressSink};
use lc_types::maintenance::{StorageCategory, StorageReport};
use lc_types::{AppError, AppResult, ErrorCode};

use super::{invalid, linked, safe};

const AGE: Duration = Duration::from_secs(2 * 24 * 60 * 60);
const TTL: Duration = Duration::from_secs(60 * 60);
const LIMIT: usize = 200_000;

struct Candidate {
    category: String,
    relative: PathBuf,
    bytes: u64,
    modified: SystemTime,
}
struct Plan {
    root: PathBuf,
    created: SystemTime,
    files: Vec<Candidate>,
}
static PLANS: OnceLock<Mutex<HashMap<String, Plan>>> = OnceLock::new();

fn plans() -> &'static Mutex<HashMap<String, Plan>> {
    PLANS.get_or_init(Mutex::default)
}

fn disposable(category: &str, relative: &Path) -> bool {
    if category != "cache" && category != "logs" {
        return false;
    }
    let lower = relative.to_string_lossy().to_lowercase();
    let name = relative
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    if matches!(
        name.as_str(),
        "latest.log" | "current.log" | "debug.log" | "mineup.log"
    ) {
        return false;
    }
    if relative
        .components()
        .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
        || [
            "download",
            "staging",
            "partial",
            "mihomo",
            "credential",
            "token",
        ]
        .iter()
        .any(|s| lower.contains(s))
        || [".part", ".tmp", ".lock", ".db", ".sqlite", ".wal", ".shm"]
            .iter()
            .any(|s| lower.ends_with(s))
    {
        return false;
    }
    if category == "logs" {
        return name.contains(".log.")
            || [".log", ".txt", ".gz"].iter().any(|s| lower.ends_with(s));
    }
    true
}

fn walk(
    dir: &Path,
    category: &str,
    root: &Path,
    report: &mut StorageCategory,
    files: &mut Vec<Candidate>,
    count: &mut usize,
) -> AppResult<()> {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(path) = pending.pop() {
        *count += 1;
        if *count > LIMIT {
            return Err(invalid("storage scan entry limit exceeded"));
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if linked(&meta) {
            continue;
        }
        safe(&path)?;
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        } else if meta.is_file() {
            report.bytes = report.bytes.saturating_add(meta.len());
            report.files += 1;
            let rel = path
                .strip_prefix(root)
                .map_err(|_| invalid("storage path escaped root"))?;
            let modified = meta.modified()?;
            if disposable(category, rel) && modified.elapsed().is_ok_and(|age| age >= AGE) {
                files.push(Candidate {
                    category: category.into(),
                    relative: rel.into(),
                    bytes: meta.len(),
                    modified,
                });
                report.cleanable = true;
            }
        }
    }
    Ok(())
}

/// Measures managed storage and saves a bounded, process-private cleanup plan for one hour.
pub fn storage_scan(paths: &Paths) -> AppResult<StorageReport> {
    safe(paths.root())?;
    let mut categories = Vec::new();
    let mut files = Vec::new();
    let mut count = 0;
    for (id, dir) in [
        ("instances", paths.instances()),
        ("assets", paths.assets()),
        ("libraries", paths.libraries()),
        ("java", paths.java()),
        ("backups", paths.backups()),
        ("cache", paths.cache()),
        ("logs", paths.logs()),
    ] {
        let mut report = StorageCategory {
            id: id.into(),
            bytes: 0,
            files: 0,
            cleanable: false,
        };
        walk(&dir, id, paths.root(), &mut report, &mut files, &mut count)?;
        categories.push(report);
    }
    let scan_id = uuid::Uuid::new_v4().to_string();
    let mut store = plans()
        .lock()
        .map_err(|_| AppError::internal("cleanup plan lock poisoned"))?;
    store.retain(|_, plan| plan.created.elapsed().is_ok_and(|age| age < TTL));
    if store.len() >= 8 {
        if let Some(oldest) = store
            .iter()
            .min_by_key(|(_, plan)| plan.created)
            .map(|(key, _)| key.clone())
        {
            store.remove(&oldest);
        }
    }
    store.insert(
        scan_id.clone(),
        Plan {
            root: paths.root().into(),
            created: SystemTime::now(),
            files,
        },
    );
    Ok(StorageReport {
        scan_id,
        categories,
    })
}

/// Removes only old cache/log files from a matching scan, skipping changed or linked files.
/// A plan is consumed once, including cancellation, so cleanup must be rescanned before retry.
pub fn storage_clean(
    paths: &Paths,
    scan_id: &str,
    categories: &[String],
    sink: &dyn ProgressSink,
) -> AppResult<()> {
    if categories.is_empty() || categories.iter().any(|s| s != "cache" && s != "logs") {
        return Err(invalid("only cache and logs can be cleaned"));
    }
    let plan = plans()
        .lock()
        .map_err(|_| AppError::internal("cleanup plan lock poisoned"))?
        .remove(scan_id)
        .ok_or_else(|| AppError::new(ErrorCode::NotFound, "storage scan expired"))?;
    if plan.root != paths.root() || !plan.created.elapsed().is_ok_and(|age| age < TTL) {
        return Err(invalid("storage scan expired or root changed"));
    }
    let selected: HashSet<_> = categories.iter().map(String::as_str).collect();
    let mut freed = 0;
    for entry in plan.files {
        sink.check_cancelled()?;
        if !selected.contains(entry.category.as_str()) {
            continue;
        }
        super::relative(&entry.relative)?;
        if !entry.relative.starts_with(&entry.category)
            || !disposable(&entry.category, &entry.relative)
        {
            continue;
        }
        let path = paths.root().join(&entry.relative);
        if safe(&path).is_err() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file()
            || linked(&meta)
            || meta.len() != entry.bytes
            || meta.modified().ok() != Some(entry.modified)
            || !entry.modified.elapsed().is_ok_and(|age| age >= AGE)
        {
            continue;
        }
        if fs::remove_file(path).is_ok() {
            freed += entry.bytes;
        }
        sink.progress(freed, None, "stages.storageClean");
    }
    sink.log(&format!("Freed {freed} bytes from scanned cache/log files"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lc_runtime::NullSink;
    use std::fs::{File, FileTimes};

    #[test]
    fn current_log_names_and_download_parts_are_never_disposable() {
        for path in [
            "logs/latest.log",
            "logs/current.log",
            "logs/debug.log",
            "logs/mineup.log",
            "cache/archive.part",
        ] {
            let category = if path.starts_with("logs/") {
                "logs"
            } else {
                "cache"
            };
            assert!(!disposable(category, Path::new(path)), "{path}");
        }
        assert!(disposable("logs", Path::new("logs/mineup.log.2026-10-01")));
    }

    fn old(path: &Path, text: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                FileTimes::new().set_modified(SystemTime::now() - AGE - Duration::from_secs(60)),
            )
            .unwrap();
    }

    #[test]
    fn cleanup_preserves_worlds_backups_download_parts_and_changed_files() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path());
        for name in [
            "cache/old.bin",
            "cache/changed.bin",
            "cache/active.part",
            "cache/downloads/old.jar",
            "logs/old.log",
            "backups/old",
            "instances/world/level.dat",
        ] {
            old(&temp.path().join(name), b"old");
        }
        fs::write(temp.path().join("cache/recent.bin"), b"recent").unwrap();
        let scan = storage_scan(&paths).unwrap();
        assert_eq!(scan.categories.len(), 7);
        fs::write(temp.path().join("cache/changed.bin"), b"changed").unwrap();
        storage_clean(
            &paths,
            &scan.scan_id,
            &["cache".into(), "logs".into()],
            &NullSink::default(),
        )
        .unwrap();
        assert!(!temp.path().join("cache/old.bin").exists());
        assert!(!temp.path().join("logs/old.log").exists());
        for name in [
            "cache/changed.bin",
            "cache/active.part",
            "cache/downloads/old.jar",
            "cache/recent.bin",
            "backups/old",
            "instances/world/level.dat",
        ] {
            assert!(temp.path().join(name).exists(), "{name}");
        }
        assert!(storage_clean(
            &paths,
            &scan.scan_id,
            &["cache".into()],
            &NullSink::default()
        )
        .is_err());
    }

    #[test]
    fn forged_plan_and_protected_categories_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path());
        old(&paths.cache().join("old.bin"), b"old");
        let scan = storage_scan(&paths).unwrap();
        assert!(storage_clean(
            &paths,
            &scan.scan_id,
            &["instances".into()],
            &NullSink::default()
        )
        .is_err());
        assert!(storage_clean(
            &paths,
            "../../evil",
            &["cache".into()],
            &NullSink::default()
        )
        .is_err());
        assert!(paths.cache().join("old.bin").exists());
    }

    #[test]
    fn scan_skips_linked_trees_and_cleans_only_unrelated_managed_files() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path());
        old(&outside.path().join("external.bin"), b"external-must-stay");
        old(&paths.cache().join("old.bin"), b"old");
        old(&paths.logs().join("old.log"), b"log");
        for relative in [
            "instances/linked-config",
            "assets/linked-assets",
            "cache/linked-cache",
            "libraries",
        ] {
            let link = temp.path().join(relative);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            #[cfg(windows)]
            {
                let result = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(link.to_string_lossy().replace('/', "\\"))
                    .arg(outside.path().to_string_lossy().replace('/', "\\"))
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        }
        let report = storage_scan(&paths).unwrap();
        assert_eq!(
            report
                .categories
                .iter()
                .map(|category| category.files)
                .sum::<u64>(),
            2
        );
        assert!(report
            .categories
            .iter()
            .filter(|category| category.cleanable)
            .all(|category| category.id == "cache" || category.id == "logs"));
        assert_eq!(
            report
                .categories
                .iter()
                .filter(|category| category.cleanable)
                .count(),
            2
        );
        storage_clean(
            &paths,
            &report.scan_id,
            &["cache".into(), "logs".into()],
            &NullSink::default(),
        )
        .unwrap();
        assert!(!paths.cache().join("old.bin").exists());
        assert!(!paths.logs().join("old.log").exists());
        assert_eq!(
            fs::read(outside.path().join("external.bin")).unwrap(),
            b"external-must-stay"
        );
        for relative in [
            "instances/linked-config",
            "assets/linked-assets",
            "cache/linked-cache",
            "libraries",
        ] {
            #[cfg(windows)]
            fs::remove_dir(temp.path().join(relative)).unwrap();
            #[cfg(unix)]
            fs::remove_file(temp.path().join(relative)).unwrap();
        }
    }
}
