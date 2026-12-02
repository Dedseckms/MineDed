//! Owner: core.

use lc_types::content::ContentKind;
use lc_types::instance::{Instance, InstancePatch, InstanceSpec, LaunchOpts, RunState};
use lc_types::task::{TaskEvent, TaskKind};
use lc_types::{AppError, AppResult, ErrorCode, InstanceId, TaskId};
use tauri::ipc::Channel;
use tauri::{AppHandle, State};

use crate::state::AppState;
use crate::tasks::{spawn_exclusive_task, spawn_task};

#[tauri::command]
#[specta::specta]
pub async fn instance_list(state: State<'_, AppState>) -> AppResult<Vec<Instance>> {
    state.instances.list().await
}

#[tauri::command]
#[specta::specta]
pub async fn instance_get(state: State<'_, AppState>, id: InstanceId) -> AppResult<Instance> {
    state.instances.get(id).await
}

#[tauri::command]
#[specta::specta]
pub async fn instance_create(
    app: AppHandle,
    state: State<'_, AppState>,
    spec: InstanceSpec,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    let svc = state.instances.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::InstanceCreate,
        "tasks.instanceCreate",
        on_event,
        move |sink| async move { svc.create(spec, &*sink).await.map(|_| ()) },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn instance_clone(
    app: AppHandle,
    state: State<'_, AppState>,
    id: InstanceId,
    name: String,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    let svc = state.instances.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::InstanceCreate,
        "tasks.instanceClone",
        on_event,
        move |sink| async move { svc.clone_instance(id, &name, &*sink).await.map(|_| ()) },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn instance_update(
    state: State<'_, AppState>,
    id: InstanceId,
    patch: InstancePatch,
) -> AppResult<Instance> {
    let _access = state.tasks.data_access().await;
    state.instances.update(id, patch).await
}

#[tauri::command]
#[specta::specta]
pub async fn instance_delete(state: State<'_, AppState>, id: InstanceId) -> AppResult<()> {
    let _access = state.tasks.data_access().await;
    state.instances.delete(id).await
}

#[tauri::command]
#[specta::specta]
pub async fn instance_repair(
    app: AppHandle,
    state: State<'_, AppState>,
    id: InstanceId,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    let svc = state.instances.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::InstanceRepair,
        "tasks.instanceRepair",
        on_event,
        move |sink| async move { svc.repair(id, &*sink).await },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn instance_game_dir(state: State<'_, AppState>, id: InstanceId) -> AppResult<String> {
    Ok(state.instances.game_dir(id).to_string_lossy().into_owned())
}

/// Opens the instance folder of one content kind in the system file manager,
/// creating it first (`kind` null = the game folder itself).
///
/// Done in Rust on purpose: the WebView has no file-system permissions, and
/// `opener:allow-open-path` cannot create a folder that does not exist yet.
#[tauri::command]
#[specta::specta]
pub async fn instance_open_dir(
    state: State<'_, AppState>,
    id: InstanceId,
    kind: Option<ContentKind>,
) -> AppResult<()> {
    let _access = state.tasks.data_access().await;
    state.instances.get(id).await?;
    let mut dir = state.instances.game_dir(id);
    if let Some(kind) = kind {
        let sub = match kind {
            ContentKind::Mod => "mods",
            ContentKind::ResourcePack => "resourcepacks",
            ContentKind::Shader => "shaderpacks",
            ContentKind::DataPack => "datapacks",
            ContentKind::Modpack => {
                return Err(AppError::new(
                    ErrorCode::InvalidInput,
                    "modpacks are imported as instances",
                ))
            }
        };
        dir = dir.join(sub);
    }
    tokio::fs::create_dir_all(&dir).await.map_err(|e| {
        AppError::new(ErrorCode::Io, "cannot create the folder")
            .detail("path", dir.display().to_string())
            .detail("error", e.to_string())
    })?;
    tauri_plugin_opener::open_path(dir.to_string_lossy().into_owned(), None::<String>)
        .map_err(|_| AppError::new(ErrorCode::Io, "cannot open the folder"))?;
    Ok(())
}

/// Returns once the JVM is running; state/logs arrive via `instance://*` events.
#[tauri::command]
#[specta::specta]
pub async fn instance_launch(
    app: AppHandle,
    state: State<'_, AppState>,
    id: InstanceId,
    opts: LaunchOpts,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    let launcher = state.launcher.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::Launch,
        "tasks.launch",
        on_event,
        move |sink| async move { launcher.launch(id, opts, &*sink).await },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn instance_kill(state: State<'_, AppState>, id: InstanceId) -> AppResult<()> {
    state.launcher.kill(id).await
}

#[tauri::command]
#[specta::specta]
pub async fn instance_state(state: State<'_, AppState>, id: InstanceId) -> AppResult<RunState> {
    Ok(state.launcher.state(id))
}

/// Uses the same local mod hashing as room admission; never reads files in the WebView.
#[tauri::command]
#[specta::specta]
pub async fn instance_signature(
    state: State<'_, AppState>,
    id: InstanceId,
) -> AppResult<lc_types::room::InstanceSig> {
    let _access = state.tasks.data_access().await;
    let instance = state.instances.get(id).await?;
    let mods_hash = lc_p2p::mods_hash(&state.instances.game_dir(id).join("mods")).await?;
    Ok(lc_types::room::InstanceSig {
        mc: instance.mc,
        loader: instance.loader.kind,
        loader_version: instance.loader.version,
        mods_hash,
    })
}

/// Refuses maintenance while another task or any game may modify managed files.
pub(crate) async fn maintenance_idle(state: &AppState) -> AppResult<()> {
    if state.tasks.list().iter().any(|task| {
        !matches!(
            task.status,
            lc_types::task::TaskStatus::Succeeded
                | lc_types::task::TaskStatus::Failed
                | lc_types::task::TaskStatus::Cancelled
        )
    }) {
        return Err(AppError::new(
            ErrorCode::Conflict,
            "maintenance requires idle tasks",
        ));
    }
    for instance in state.instances.list().await? {
        if matches!(
            state.launcher.state(instance.id),
            RunState::Running | RunState::Preparing
        ) {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "maintenance requires stopped games",
            ));
        }
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn instance_backups(
    state: State<'_, AppState>,
    id: InstanceId,
) -> AppResult<Vec<lc_types::maintenance::BackupInfo>> {
    state.instances.get(id).await?;
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || lc_core::maintenance::backup_list(&paths, id))
        .await
        .map_err(|_| AppError::internal("backup listing worker failed"))?
}

#[tauri::command]
#[specta::specta]
pub async fn instance_backup_create(
    app: AppHandle,
    state: State<'_, AppState>,
    id: InstanceId,
    scope: lc_types::maintenance::BackupScope,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    state.instances.get(id).await?;
    maintenance_idle(&state).await?;
    let paths = state.paths.clone();
    let launcher = state.launcher.clone();
    let registry = state.tasks.clone();
    Ok(spawn_exclusive_task(
        &app,
        &state.tasks,
        TaskKind::InstanceExport,
        "tasks.backupCreate",
        on_event,
        move |sink| async move {
            use lc_runtime::ProgressSink;
            sink.checkpoint().await?;
            maintenance_worker_idle(&registry, &*launcher, id, sink.task_id())?;
            let worker_sink = sink.clone();
            tokio::task::spawn_blocking(move || {
                lc_core::maintenance::backup_create(&paths, id, scope, &*worker_sink).map(|_| ())
            })
            .await
            .map_err(|_| AppError::internal("backup worker failed"))??;
            sink.checkpoint().await
        },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn instance_backup_restore(
    app: AppHandle,
    state: State<'_, AppState>,
    id: InstanceId,
    backup_id: String,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    state.instances.get(id).await?;
    maintenance_idle(&state).await?;
    let paths = state.paths.clone();
    let launcher = state.launcher.clone();
    let registry = state.tasks.clone();
    Ok(spawn_exclusive_task(
        &app,
        &state.tasks,
        TaskKind::InstanceRepair,
        "tasks.backupRestore",
        on_event,
        move |sink| async move {
            use lc_runtime::ProgressSink;
            sink.checkpoint().await?;
            maintenance_worker_idle(&registry, &*launcher, id, sink.task_id())?;
            tokio::task::spawn_blocking(move || {
                lc_core::maintenance::backup_restore(&paths, id, &backup_id, &*sink)
            })
            .await
            .map_err(|_| AppError::internal("restore worker failed"))?
        },
    ))
}

fn maintenance_worker_idle(
    _registry: &crate::tasks::TaskRegistry,
    launcher: &dyn lc_core::GameLauncher,
    id: InstanceId,
    _task_id: TaskId,
) -> AppResult<()> {
    if matches!(launcher.state(id), RunState::Running | RunState::Preparing) {
        return Err(AppError::new(
            ErrorCode::Conflict,
            "maintenance requires a stopped game",
        ));
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn instance_diagnose(
    state: State<'_, AppState>,
    id: InstanceId,
) -> AppResult<Vec<lc_types::maintenance::CrashFinding>> {
    state.instances.get(id).await?;
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || lc_core::maintenance::diagnose(&paths, id))
        .await
        .map_err(|_| AppError::internal("diagnostic worker failed"))?
}

#[tauri::command]
#[specta::specta]
pub async fn instance_diagnostics_export(
    state: State<'_, AppState>,
    id: InstanceId,
) -> AppResult<String> {
    state.instances.get(id).await?;
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || lc_core::maintenance::diagnostics_export(&paths, id))
        .await
        .map_err(|_| AppError::internal("diagnostic export worker failed"))?
}
