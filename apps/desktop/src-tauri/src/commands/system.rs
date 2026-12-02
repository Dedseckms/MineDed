//! Owner: core.

use lc_types::system::{MemoryRecommendation, SystemInfo};
use lc_types::{AppResult, InstanceId};
use tauri::State;

use crate::state::AppState;

#[tauri::command]
#[specta::specta]
pub async fn system_info(state: State<'_, AppState>) -> AppResult<SystemInfo> {
    state.system.info().await
}

#[tauri::command]
#[specta::specta]
pub async fn ram_recommend(
    state: State<'_, AppState>,
    id: InstanceId,
) -> AppResult<MemoryRecommendation> {
    state.system.recommend_memory(id).await
}

#[tauri::command]
#[specta::specta]
pub async fn system_storage_scan(
    state: State<'_, AppState>,
) -> AppResult<lc_types::maintenance::StorageReport> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || lc_core::maintenance::storage_scan(&paths))
        .await
        .map_err(|_| lc_types::AppError::internal("storage scan worker failed"))?
}

#[tauri::command]
#[specta::specta]
pub async fn system_storage_clean(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    scan_id: String,
    categories: Vec<String>,
    on_event: tauri::ipc::Channel<lc_types::task::TaskEvent>,
) -> AppResult<lc_types::TaskId> {
    super::instances::maintenance_idle(&state).await?;
    let paths = state.paths.clone();
    let registry = state.tasks.clone();
    Ok(crate::tasks::spawn_task(
        &app,
        &state.tasks,
        lc_types::task::TaskKind::InstanceRepair,
        "tasks.storageClean",
        on_event,
        move |sink| async move {
            use lc_runtime::ProgressSink;
            sink.checkpoint().await?;
            if registry.list().iter().any(|task| {
                task.id != sink.task_id()
                    && !matches!(
                        task.status,
                        lc_types::task::TaskStatus::Succeeded
                            | lc_types::task::TaskStatus::Failed
                            | lc_types::task::TaskStatus::Cancelled
                    )
            }) {
                return Err(lc_types::AppError::new(
                    lc_types::ErrorCode::Conflict,
                    "cleanup requires idle tasks",
                ));
            }
            tokio::task::spawn_blocking(move || {
                lc_core::maintenance::storage_clean(&paths, &scan_id, &categories, &*sink)
            })
            .await
            .map_err(|_| lc_types::AppError::internal("storage cleanup worker failed"))?
        },
    ))
}
