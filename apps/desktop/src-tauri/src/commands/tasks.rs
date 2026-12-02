//! Owner: lead.

use crate::events::TasksChangedEvent;
use lc_types::task::TaskSummary;
use lc_types::{AppResult, TaskId};
use tauri::{AppHandle, State};
use tauri_specta::Event;

use crate::state::AppState;

#[tauri::command]
#[specta::specta]
pub async fn tasks_list(state: State<'_, AppState>) -> AppResult<Vec<TaskSummary>> {
    Ok(state.tasks.list())
}

#[tauri::command]
#[specta::specta]
pub async fn task_cancel(state: State<'_, AppState>, id: TaskId) -> AppResult<()> {
    state.tasks.cancel(id)
}

#[tauri::command]
#[specta::specta]
pub async fn task_pause(state: State<'_, AppState>, id: TaskId) -> AppResult<()> {
    state.tasks.pause(id)
}

#[tauri::command]
#[specta::specta]
pub async fn task_resume(state: State<'_, AppState>, id: TaskId) -> AppResult<()> {
    state.tasks.resume(id)
}

#[tauri::command]
#[specta::specta]
pub async fn task_remove(app: AppHandle, state: State<'_, AppState>, id: TaskId) -> AppResult<()> {
    state.tasks.remove(id).await?;
    let _ = TasksChangedEvent(state.tasks.list()).emit(&app);
    Ok(())
}
