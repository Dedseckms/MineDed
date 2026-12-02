//! Owner: mods. Includes modpack import/export and performance presets.

use lc_runtime::ProgressSink;
use lc_types::content::ManualDownload;
use lc_types::content::{
    ContentFilter, ContentKind, ContentSourceKind, ContentVersion, ContentVersionRef,
    InstalledContent, InstalledMark, LocalDepIssue, ResolvePlan, SearchPage, SearchQuery,
};
use lc_types::instance::{PackFormat, PerfPreset};
use lc_types::task::{TaskEvent, TaskKind};
use lc_types::{AppResult, InstanceId, TaskId};
use tauri::ipc::Channel;
use tauri::{AppHandle, State};

use crate::state::AppState;
use crate::tasks::{spawn_exclusive_task, spawn_task};

#[tauri::command]
#[specta::specta]
pub async fn content_search(
    state: State<'_, AppState>,
    query: SearchQuery,
) -> AppResult<SearchPage> {
    state.content.search(query).await
}

#[tauri::command]
#[specta::specta]
pub async fn content_versions(
    state: State<'_, AppState>,
    source: ContentSourceKind,
    project_id: String,
    filter: ContentFilter,
) -> AppResult<Vec<ContentVersion>> {
    state.content.versions(source, &project_id, filter).await
}

#[tauri::command]
#[specta::specta]
pub async fn content_resolve(
    state: State<'_, AppState>,
    instance: InstanceId,
    picks: Vec<ContentVersionRef>,
) -> AppResult<ResolvePlan> {
    state.instances.get(instance).await?;
    let plan = state.content.resolve(instance, picks).await?;
    let pins = lc_content::pins::list(&state.paths, instance).await?;
    let installed = state.content.list(instance).await?;
    lc_content::pins::check_versions(&pins, &installed, &plan.install)?;
    Ok(plan)
}

#[tauri::command]
#[specta::specta]
pub async fn content_install(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: InstanceId,
    plan: ResolvePlan,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    state.instances.get(instance).await?;
    let svc = state.content.clone();
    let paths = state.paths.clone();
    let instances = state.instances.clone();
    let launcher = state.launcher.clone();
    Ok(spawn_exclusive_task(
        &app,
        &state.tasks,
        TaskKind::ContentInstall,
        "tasks.contentInstall",
        on_event,
        move |sink| async move {
            instances.get(instance).await?;
            if launcher.state(instance) != lc_types::instance::RunState::Stopped {
                return Err(lc_types::AppError::new(
                    lc_types::ErrorCode::Conflict,
                    "stop the instance before changing content",
                ));
            }
            sink.checkpoint().await?;
            let pins = lc_content::pins::list(&paths, instance).await?;
            let installed = svc.list(instance).await?;
            lc_content::pins::check_versions(&pins, &installed, &plan.install)?;
            if !plan.conflicts.is_empty() {
                return Err(lc_types::AppError::new(
                    lc_types::ErrorCode::Conflict,
                    "resolve content conflicts before installing",
                ));
            }
            if !plan.install.is_empty() {
                let backup_sink = sink.clone();
                tokio::task::spawn_blocking(move || {
                    lc_core::maintenance::backup_create(
                        &paths,
                        instance,
                        lc_types::maintenance::BackupScope::Assembly,
                        &*backup_sink,
                    )
                })
                .await
                .map_err(|e| lc_types::AppError::internal(format!("backup task failed: {e}")))??;
            }
            sink.checkpoint().await?;
            svc.install(instance, plan, &*sink).await
        },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn content_list(
    state: State<'_, AppState>,
    instance: InstanceId,
) -> AppResult<Vec<InstalledContent>> {
    state.content.list(instance).await
}

/// Returns the installed file names whose versions are pinned.
#[tauri::command]
#[specta::specta]
pub async fn content_pins(
    state: State<'_, AppState>,
    instance: InstanceId,
) -> AppResult<Vec<String>> {
    state.instances.get(instance).await?;
    lc_content::pins::list(&state.paths, instance).await
}

/// Sets a version pin on an existing managed content file.
#[tauri::command]
#[specta::specta]
pub async fn content_set_pinned(
    state: State<'_, AppState>,
    instance: InstanceId,
    file_name: String,
    pinned: bool,
) -> AppResult<()> {
    let _access = state.tasks.data_access().await;
    state.instances.get(instance).await?;
    let installed = state.content.list(instance).await?;
    lc_content::pins::set(&state.paths, instance, &file_name, pinned, &installed).await
}

/// Update badges and page slugs of the installed files (network bound; the
/// list itself comes at once from `content_list`).
#[tauri::command]
#[specta::specta]
pub async fn content_marks(
    state: State<'_, AppState>,
    instance: InstanceId,
) -> AppResult<Vec<InstalledMark>> {
    state.content.marks(instance).await
}

#[tauri::command]
#[specta::specta]
pub async fn content_set_enabled(
    state: State<'_, AppState>,
    instance: InstanceId,
    file_name: String,
    enabled: bool,
) -> AppResult<()> {
    let _access = state.tasks.data_access().await;
    state.instances.get(instance).await?;
    state
        .content
        .set_enabled(instance, &file_name, enabled)
        .await
}

#[tauri::command]
#[specta::specta]
pub async fn content_remove(
    state: State<'_, AppState>,
    instance: InstanceId,
    file_name: String,
) -> AppResult<()> {
    let _access = state.tasks.data_access().await;
    state.instances.get(instance).await?;
    state.content.remove(instance, &file_name).await
}

/// Copies local files/folders into the instance (`kind` picks the folder; wrong type → `invalidInput`).
#[tauri::command]
#[specta::specta]
pub async fn content_add_local(
    state: State<'_, AppState>,
    instance: InstanceId,
    kind: ContentKind,
    paths: Vec<String>,
) -> AppResult<Vec<InstalledContent>> {
    let _access = state.tasks.data_access().await;
    state.instances.get(instance).await?;
    state.content.add_local(instance, kind, paths).await
}

/// Dependency problems of local mod jars (`fileNames` empty = every local mod).
#[tauri::command]
#[specta::specta]
pub async fn content_check_local(
    state: State<'_, AppState>,
    instance: InstanceId,
    file_names: Vec<String>,
) -> AppResult<Vec<LocalDepIssue>> {
    state.content.check_local(instance, file_names).await
}

#[tauri::command]
#[specta::specta]
pub async fn content_update_all(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: InstanceId,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    state.instances.get(instance).await?;
    let svc = state.content.clone();
    let paths = state.paths.clone();
    let launcher = state.launcher.clone();
    Ok(spawn_exclusive_task(
        &app,
        &state.tasks,
        TaskKind::ContentUpdate,
        "tasks.contentUpdate",
        on_event,
        move |sink| async move {
            if launcher.state(instance) != lc_types::instance::RunState::Stopped {
                return Err(lc_types::AppError::new(
                    lc_types::ErrorCode::Conflict,
                    "stop the instance before changing content",
                ));
            }
            sink.checkpoint().await?;
            let backup_sink = sink.clone();
            tokio::task::spawn_blocking(move || {
                lc_core::maintenance::backup_create(
                    &paths,
                    instance,
                    lc_types::maintenance::BackupScope::Assembly,
                    &*backup_sink,
                )
            })
            .await
            .map_err(|e| lc_types::AppError::internal(format!("backup task failed: {e}")))??;
            sink.checkpoint().await?;
            svc.update_all(instance, &*sink).await
        },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn preset_apply(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: InstanceId,
    preset: PerfPreset,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    let svc = state.presets.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::PresetApply,
        "tasks.presetApply",
        on_event,
        move |sink| async move { svc.apply(instance, preset, &*sink).await },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn instance_import(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    let svc = state.packs.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::InstanceImport,
        "tasks.instanceImport",
        on_event,
        move |sink| async move { svc.import(&path, &*sink).await.map(|_| ()) },
    ))
}

/// Installs a Modrinth modpack as a new instance (`versionId` null = latest; CurseForge is disabled).
#[tauri::command]
#[specta::specta]
pub async fn modpack_install(
    app: AppHandle,
    state: State<'_, AppState>,
    source: ContentSourceKind,
    project_id: String,
    version_id: Option<String>,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    let svc = state.packs.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::InstanceImport,
        "tasks.modpackInstall",
        on_event,
        move |sink| async move {
            svc.install_remote(source, &project_id, version_id.as_deref(), &*sink)
                .await
                .map(|_| ())
        },
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn instance_export(
    app: AppHandle,
    state: State<'_, AppState>,
    id: InstanceId,
    format: PackFormat,
    path: String,
    on_event: Channel<TaskEvent>,
) -> AppResult<TaskId> {
    let svc = state.packs.clone();
    Ok(spawn_task(
        &app,
        &state.tasks,
        TaskKind::InstanceExport,
        "tasks.instanceExport",
        on_event,
        move |sink| async move { svc.export(id, format, &path, &*sink).await },
    ))
}

/// Pack files of the last import that must be downloaded by hand, with a link
/// to this exact file version for the pack's game version and loader.
#[tauri::command]
#[specta::specta]
pub async fn instance_manual_downloads(
    state: State<'_, AppState>,
    id: InstanceId,
) -> AppResult<Vec<ManualDownload>> {
    state.content.manual_downloads(&id).await
}
