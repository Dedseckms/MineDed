use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use lc_runtime::Paths;
use lc_types::maintenance::CrashFinding;
use lc_types::{AppResult, InstanceId};
use regex::Regex;

use super::{exists, safe};

const READ_LIMIT: u64 = 512 * 1024;

fn tail(path: &Path) -> AppResult<String> {
    safe(path)?;
    if !fs::symlink_metadata(path)?.is_file() {
        return Ok(String::new());
    }
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(String::new());
    }
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(READ_LIMIT)))?;
    let mut bytes = Vec::new();
    file.take(READ_LIMIT).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn evidence(paths: &Paths, id: InstanceId) -> AppResult<String> {
    let game = paths.instance(id).join("minecraft");
    let latest = game.join("logs/latest.log");
    let mut text = String::new();
    if exists(&latest)? {
        text.push_str(&tail(&latest)?);
    }
    let crashes = game.join("crash-reports");
    if exists(&crashes)? {
        let mut newest = None;
        for item in fs::read_dir(crashes)?.take(1000) {
            let item = item?;
            let path = item.path();
            safe(&path)?;
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_file() || path.extension().and_then(|s| s.to_str()) != Some("txt") {
                continue;
            }
            let modified = meta.modified()?;
            if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                newest = Some((modified, path));
            }
        }
        if let Some((_, path)) = newest {
            text.push_str("\n--- latest crash report ---\n");
            text.push_str(&tail(&path)?);
        }
    }
    Ok(text)
}

fn findings(text: &str) -> Vec<CrashFinding> {
    let text = text.to_lowercase();
    [
        (
            "java",
            &[
                "unsupportedclassversionerror",
                "class file version",
                "requires java",
                "unsupported major.minor",
            ][..],
        ),
        (
            "oom",
            &[
                "outofmemoryerror",
                "could not reserve enough space",
                "native memory allocation (malloc) failed",
                "gc overhead limit exceeded",
            ][..],
        ),
        (
            "dependency",
            &[
                "requires version",
                "missing mandatory dependencies",
                "depends on",
                "mod resolution encountered an incompatible mod set",
                "incompatible mod set!",
            ][..],
        ),
        (
            "loader",
            &[
                "mixin apply failed",
                "mixintransformererror",
                "modloadingexception",
                "failed to load registries",
                "loadingfailedexception",
            ][..],
        ),
    ]
    .into_iter()
    .filter(|(_, patterns)| patterns.iter().any(|p| text.contains(p)))
    .map(|(code, _)| CrashFinding {
        code: code.into(),
        title_key: format!("diagnostics.findings.{code}.title"),
        description_key: format!("diagnostics.findings.{code}.description"),
        action_key: Some(format!("diagnostics.findings.{code}.action")),
    })
    .collect()
}

/// Returns deterministic local findings from bounded recent logs; no network or AI is used.
pub fn diagnose(paths: &Paths, id: InstanceId) -> AppResult<Vec<CrashFinding>> {
    Ok(findings(&evidence(paths, id)?))
}

fn sanitize(text: &str, paths: &Paths) -> String {
    let mut text = text.to_owned();
    for home in [
        std::env::var("USERPROFILE").ok(),
        std::env::var("HOME").ok(),
        Some(paths.root().to_string_lossy().into_owned()),
    ]
    .into_iter()
    .flatten()
    {
        if !home.is_empty() {
            text = text
                .replace(&home, "[local-path]")
                .replace(&home.replace('\\', "/"), "[local-path]");
        }
    }
    let sensitive = [
        "token",
        "authorization",
        "bearer",
        "password",
        "passwd",
        "secret",
        "credential",
        "sessionid",
        "session id",
        "server address",
        "connecting to",
        "--server",
        "rcon",
        "proxy-user",
    ];
    text = text
        .lines()
        .map(|line| {
            let lower = line.to_lowercase();
            if sensitive.iter().any(|key| lower.contains(key)) {
                "[sensitive line redacted]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    for pattern in [
        r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",
        r"(?i)\b[0-9a-f]{32}\b",
        r"\b(?:\d{1,3}\.){3}\d{1,3}(?::\d+)?\b",
        r"(?i)\b[0-9a-f]{0,4}:[0-9a-f:]{2,}(?:%[a-z0-9]+)?\b",
        r"(?i)\b(?:https?|socks[45]?)://[^\s]+",
        r"(?i)[a-z]:[\\/](?:users|documents and settings)[\\/][^\\/\s]+",
        r"/(?:home|Users)/[^/\s]+",
        r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b",
    ] {
        if let Ok(regex) = Regex::new(pattern) {
            text = regex.replace_all(&text, "[redacted]").into_owned();
        }
    }
    text
}

/// Exports a bounded sanitized text report from logs only, excluding accounts and configs.
pub fn diagnostics_export(paths: &Paths, id: InstanceId) -> AppResult<String> {
    let text = evidence(paths, id)?;
    let codes = findings(&text)
        .into_iter()
        .map(|f| f.code)
        .collect::<Vec<_>>()
        .join(", ");
    let mut sanitized = sanitize(&text, paths);
    let limit = 128 * 1024;
    if sanitized.len() > limit {
        let mut start = sanitized.len() - limit;
        while !sanitized.is_char_boundary(start) {
            start += 1;
        }
        sanitized = sanitized[start..].to_owned();
    }
    Ok(format!("MineDed local diagnostics\nGenerated: {}\nLocal rules: {}\nLog excerpts (paths, credentials and addresses redacted):\n{}", chrono::Utc::now().to_rfc3339(), codes, sanitized))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_rules_and_redaction() {
        let text = "UnsupportedClassVersionError OutOfMemoryError Mixin apply failed missing mandatory dependencies\naccessToken=very-private\nBearer very-private\nC:\\Users\\Alice\\game 192.168.1.4 12345678-1234-1234-1234-123456789abc https://user:pass@server.invalid/";
        assert_eq!(findings(text).len(), 4);
        let out = sanitize(text, &Paths::new("C:/test"));
        for secret in [
            "very-private",
            "Alice",
            "192.168.1.4",
            "12345678-1234",
            "user:pass",
        ] {
            assert!(!out.contains(secret), "{secret}");
        }
    }
}
