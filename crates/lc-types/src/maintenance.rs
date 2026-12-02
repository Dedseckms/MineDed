use serde::{Deserialize, Serialize};
use specta::Type;

/// A separate snapshot of assembly files or saved worlds; scopes never overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum BackupScope {
    Assembly,
    Worlds,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub id: String,
    pub created_at: String,
    pub scope: BackupScope,
    pub files: u64,
    pub bytes: u64,
}

/// A deterministic local diagnosis, never an assertion based on remote telemetry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CrashFinding {
    pub code: String,
    pub title_key: String,
    pub description_key: String,
    pub action_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct StorageCategory {
    pub id: String,
    pub bytes: u64,
    pub files: u64,
    pub cleanable: bool,
}

/// A cleanup plan identifies the scanned files; callers cannot supply paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct StorageReport {
    pub scan_id: String,
    pub categories: Vec<StorageCategory>,
}

/// Read-only engine/network checks with localized, non-sensitive explanations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionCheck {
    pub id: String,
    pub state: String,
    pub message_key: String,
    pub latency_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionReport {
    pub checks: Vec<ConnectionCheck>,
}
