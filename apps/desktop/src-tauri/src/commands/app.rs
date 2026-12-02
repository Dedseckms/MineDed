//! Owner: release. Self-update (tauri-plugin-updater, mirrored manifest) and
//! the system tray.
//!
//! Endpoints, public key and Windows install mode live in `tauri.conf.json`
//! (`plugins.updater`). The plugin tries the endpoints in order (GitHub
//! Releases first, then the owner's mirror) and verifies every package with
//! the minisign public key before installing it.

mod tray;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use lc_runtime::ProgressSink;
use lc_types::system::UpdateInfo;
use lc_types::task::{TaskEvent, TaskKind};
use lc_types::{AppError, AppResult, ErrorCode, TaskId};
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_updater::{Update, Updater, UpdaterExt};
use tauri_specta::Event;

use crate::events::UpdateAvailableEvent;
use crate::state::AppState;
use crate::tasks::spawn_task;

#[tauri::command]
#[specta::specta]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Builds the tray icon and makes the close button hide the window instead of
/// quitting (see `tray.rs`). Called once from `lib.rs` after `AppState` is
/// managed; a platform without a tray only logs a warning.
pub fn setup_tray(app: &AppHandle) {
    tray::setup(app);
}

// Manual checks query endpoints regardless of `Settings.auto_update`, except
// for an isolated local build. Emits `update://available`
// when a newer version exists. Plain comment: doc comments leak into bindings.ts.
#[tauri::command]
#[specta::specta]
pub async fn update_check(app: AppHandle) -> AppResult<Option<UpdateInfo>> {
    if is_local_build(&app.config().identifier) {
        return Ok(None);
    }
    let info = check(&app).await?.map(|u| info_from(&u));
    if let Some(info) = &info {
        let _ = UpdateAvailableEvent(info.clone()).emit(&app);
    }
    Ok(info)
}

#[tauri::command]
#[specta::specta]
pub async fn update_install(
    app: AppHandle,
    state: State<'_, AppState>,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    ensure_updates_enabled(&app.config().identifier)?;
    let handle = app.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::AppUpdate,
        "tasks.appUpdate",
        on_event,
        move |sink| install(handle, sink),
    ))
}

/// Background check at startup. Does nothing when `Settings.auto_update` is
/// off; otherwise emits `update://available` if a newer version exists.
/// Errors (offline, blocked endpoints) are only logged.
pub fn spawn_auto_check(app: &AppHandle) {
    if is_local_build(&app.config().identifier) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let enabled = match app.try_state::<AppState>() {
            Some(state) => match state.settings.get().await {
                Ok(s) => s.auto_update,
                Err(e) => {
                    eprintln!("update: cannot read settings: {e}");
                    return;
                }
            },
            None => return,
        };
        if !enabled {
            return;
        }
        match check(&app).await {
            Ok(Some(update)) => {
                let _ = UpdateAvailableEvent(info_from(&update)).emit(&app);
            }
            Ok(None) => {}
            Err(e) => eprintln!("update: check failed: {e}"),
        }
    });
}

async fn install(app: AppHandle, sink: Arc<crate::tasks::ChannelSink>) -> AppResult<()> {
    sink.progress(0, None, "check");
    let update = check(&app)
        .await?
        .ok_or_else(|| AppError::new(ErrorCode::NotFound, "no update available"))?;
    sink.check_cancelled()?;

    let done = AtomicU64::new(0);
    let download = update.download(
        |chunk, total| {
            let now = done.fetch_add(chunk as u64, Ordering::Relaxed) + chunk as u64;
            sink.progress(now, total, "download");
        },
        || {},
    );
    let bytes = tokio::select! {
        r = download => r.map_err(|e| map_err(e, "download"))?,
        _ = sink.cancel_token().cancelled() => {
            return Err(AppError::new(ErrorCode::Cancelled, "cancelled by user"));
        }
    };
    begin_install(sink.as_ref())?;

    sink.progress(0, None, "install");
    // Windows: launches the installer (passive mode) and exits the app; the
    // installer relaunches it. Linux (AppImage/deb): files are replaced in place.
    update.install(bytes).map_err(|e| map_err(e, "install"))?;
    app.restart();
}

// Serialize the final cancellation check with disabling controls before handing
// the package to the installer, which cannot be stopped safely.
fn begin_install(sink: &dyn ProgressSink) -> AppResult<()> {
    sink.check_cancelled()?;
    if let Some(control) = sink.task_control() {
        control.begin_irreversible()?;
    }
    Ok(())
}

/// Returns `Ok(None)` when up to date. All endpoints failing is a `Network` error.
async fn check(app: &AppHandle) -> AppResult<Option<Update>> {
    if is_local_build(&app.config().identifier) {
        return Ok(None);
    }
    updater(app)?.check().await.map_err(|e| map_err(e, "check"))
}

// Only this private identifier opts out; normal release updater behavior stays intact.
fn is_local_build(identifier: &str) -> bool {
    identifier == "ru.dedseckms.mineup.preview"
}

fn ensure_updates_enabled(identifier: &str) -> AppResult<()> {
    if is_local_build(identifier) {
        return Err(AppError::new(
            ErrorCode::Conflict,
            "updates are disabled for the isolated local build",
        ));
    }
    Ok(())
}

fn updater(app: &AppHandle) -> AppResult<Updater> {
    // `UpdaterExt` panics if the plugin is not registered in `lib.rs`; turn
    // that wiring mistake into an error instead of a hung IPC call.
    match catch_unwind(AssertUnwindSafe(|| app.updater())) {
        Ok(r) => r.map_err(|e| map_err(e, "init")),
        Err(_) => Err(AppError::not_implemented(
            "updater plugin is not registered",
        )),
    }
}

fn map_err(e: tauri_plugin_updater::Error, stage: &str) -> AppError {
    use tauri_plugin_updater::Error as E;
    let code = match &e {
        E::Reqwest(_) | E::Network(_) | E::ReleaseNotFound => ErrorCode::Network,
        E::Minisign(_)
        | E::Base64(_)
        | E::SignatureUtf8(_)
        | E::SignedVersionMismatch { .. }
        | E::MissingSignedVersion => ErrorCode::HashMismatch,
        E::AuthenticationFailed => ErrorCode::PermissionDenied,
        E::Io(_) => ErrorCode::Io,
        _ => ErrorCode::Internal,
    };
    AppError::new(code, format!("update {stage} failed: {e}")).detail("stage", stage)
}

fn info_from(u: &Update) -> UpdateInfo {
    info_from_parts(
        &u.version,
        &u.current_version,
        u.body.as_deref(),
        &u.raw_json,
    )
}

/// `pub_date` is read from the raw manifest: it is already RFC 3339 there.
fn info_from_parts(
    version: &str,
    current: &str,
    body: Option<&str>,
    raw: &serde_json::Value,
) -> UpdateInfo {
    UpdateInfo {
        version: version.to_owned(),
        current_version: current.to_owned(),
        notes: body.unwrap_or_default().to_owned(),
        date: raw
            .get("pub_date")
            .and_then(|d| d.as_str())
            .map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_build_guard_only_disables_the_private_identifier() {
        let local = "ru.dedseckms.mineup.preview";
        assert!(is_local_build(local));
        assert_eq!(
            ensure_updates_enabled(local).unwrap_err().code,
            ErrorCode::Conflict
        );
        for identifier in [
            "ru.dedseckms.mineup",
            "ru.dedseckms.mineup.preview.other",
            "other.preview",
        ] {
            assert!(!is_local_build(identifier));
            assert!(ensure_updates_enabled(identifier).is_ok());
        }
    }

    struct InstallSink {
        cancel: lc_runtime::CancelToken,
        control: lc_runtime::TaskControl,
    }

    impl InstallSink {
        fn new() -> Self {
            let cancel = lc_runtime::CancelToken::new();
            let control =
                lc_runtime::TaskControl::new(cancel.clone(), false, true, Arc::new(|_| {}));
            Self { cancel, control }
        }
    }

    impl ProgressSink for InstallSink {
        fn task_id(&self) -> TaskId {
            TaskId::default()
        }

        fn emit(&self, _: TaskEvent) {}

        fn cancel_token(&self) -> &lc_runtime::CancelToken {
            &self.cancel
        }

        fn task_control(&self) -> Option<lc_runtime::TaskControl> {
            Some(self.control.clone())
        }
    }

    #[test]
    fn installer_boundary_disables_cancellation() {
        let sink = InstallSink::new();
        begin_install(&sink).unwrap();
        assert_eq!(sink.control.cancel().unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(sink.control.pause().unwrap_err().code, ErrorCode::Conflict);
        assert!(!sink.cancel.is_cancelled());
    }

    #[test]
    fn cancellation_before_installer_boundary_aborts_install() {
        let sink = InstallSink::new();
        sink.control.cancel().unwrap();
        assert_eq!(begin_install(&sink).unwrap_err().code, ErrorCode::Cancelled);
    }

    #[test]
    fn info_takes_date_from_manifest() {
        let raw = serde_json::json!({
            "version": "0.2.0",
            "notes": "fixes",
            "pub_date": "2026-10-24T10:00:00Z",
            "platforms": {}
        });
        let info = info_from_parts("0.2.0", "0.1.0", Some("fixes"), &raw);
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.current_version, "0.1.0");
        assert_eq!(info.notes, "fixes");
        assert_eq!(info.date.as_deref(), Some("2026-10-24T10:00:00Z"));
    }

    #[test]
    fn info_without_notes_and_date() {
        let info = info_from_parts("1.0.0", "0.9.0", None, &serde_json::json!({}));
        assert_eq!(info.notes, "");
        assert_eq!(info.date, None);
    }

    #[test]
    fn config_has_signed_mirrored_updater() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        assert_eq!(conf["productName"], "MineDed");
        assert_eq!(conf["identifier"], "ru.dedseckms.mineup");
        assert_eq!(conf["bundle"]["createUpdaterArtifacts"], true);
        let up = &conf["plugins"]["updater"];
        assert!(!up["pubkey"].as_str().unwrap_or_default().is_empty());
        let endpoints: Vec<&str> = up["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e.as_str())
            .collect();
        assert_eq!(
            endpoints,
            [
                "https://github.com/Dedseckms/MineDed/releases/latest/download/latest.json",
                "https://relay.dedseckms.ru/updates/latest.json",
            ]
        );
        let targets = conf["bundle"]["targets"].as_array().unwrap();
        for t in ["nsis", "msi", "appimage", "deb"] {
            assert!(targets.iter().any(|v| v == t), "missing bundle target {t}");
        }
    }
}

/// What `app_reset_data` removes; every flag is opt-in.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ResetChoices {
    /// Accounts and their tokens, plus the chat guest session.
    pub accounts: bool,
    pub instances: bool,
    /// Download cache and logs.
    pub cache: bool,
    /// Instances, libraries, assets, versions, Java, cache, logs, skins: every
    /// folder the launcher owns inside its data root, never anything outside it.
    pub remove_game_dir: bool,
}

/// Deletes selected launcher data. Unknown guest-token keys are dropped
/// through the agent's own token-store clear.
#[tauri::command]
#[specta::specta]
pub async fn app_reset_data(state: State<'_, AppState>, choices: ResetChoices) -> AppResult<()> {
    if choices.accounts {
        state.accounts.remove_all().await?;
        state.tokens.clear().await?;
        let _ = state.social.disconnect().await;
    }
    if let Some(key) = guest_key(state.settings.as_ref()).await {
        let _ = state.tokens.delete(&key).await;
    }
    if choices.instances {
        state.instances.delete_all().await?;
    }
    let paths = &state.paths;
    if choices.cache {
        remove_optional(&paths.cache()).await?;
    }
    if choices.remove_game_dir {
        // Only the launcher's own folders under the data root: the root itself
        // (or its parent, e.g. %APPDATA%) may be shared with other programs.
        let root = paths.root();
        for dir in paths.game_dirs() {
            if dir.starts_with(root) && dir != root {
                remove_optional(&dir).await?;
            }
        }
    }
    Ok(())
}

/// Keyring key of the chat guest token for the configured hub.
async fn guest_key(settings: &dyn lc_runtime::SettingsStore) -> Option<String> {
    let settings = settings.get().await.ok()?;
    let raw = if settings.hub_url.trim().is_empty() {
        lc_types::settings::DEFAULT_HUB_URL
    } else {
        settings.hub_url.trim()
    };
    Some(lc_chat::guest_key(&url::Url::parse(raw).ok()?))
}

/// Removes a directory, ignoring "already gone".
async fn remove_optional(dir: &std::path::Path) -> AppResult<()> {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::new(ErrorCode::Io, "remove failed")
            .detail("path", dir.display().to_string())
            .detail("error", e.to_string())),
    }
}

/// Mirrors the `close_to_tray` preference into the tray state.
pub fn apply_close_to_tray(app: &AppHandle, enabled: bool) {
    tray::set_close_to_tray(app, enabled);
}

/// Quits the app: stops the VPN, rooms and voice first, then exits.
#[tauri::command]
#[specta::specta]
pub fn app_quit(app: AppHandle) {
    tray::quit_now(&app);
}
