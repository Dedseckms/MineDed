//! Long-running work: every command that may take >100 ms spawns a task,
//! returns its `TaskId` immediately and streams `TaskEvent`s to the caller's
//! `Channel`. The UI never awaits the work itself.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use lc_runtime::{CancelToken, ControlSnapshot, ProgressSink, TaskControl};
use lc_types::task::{TaskEvent, TaskKind, TaskStatus, TaskSummary};
use lc_types::{AppError, AppResult, ErrorCode, TaskId};
use tauri::ipc::Channel;
use tauri::AppHandle;
use tauri_specta::Event;

use crate::events::TasksChangedEvent;

struct Entry {
    summary: TaskSummary,
    control: TaskControl,
    finished: Arc<tokio::sync::Notify>,
    revision: u64,
}

#[derive(Default)]
pub struct TaskRegistry {
    inner: Mutex<HashMap<TaskId, Entry>>,
    data_access: Arc<tokio::sync::RwLock<()>>,
}

impl TaskRegistry {
    pub fn list(&self) -> Vec<TaskSummary> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<_> = map.values().map(|e| e.summary.clone()).collect();
        v.sort_by_key(|s| s.id);
        v
    }

    pub fn cancel(&self, id: TaskId) -> AppResult<()> {
        self.control(id)?.cancel()
    }

    fn control(&self, id: TaskId) -> AppResult<TaskControl> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map
            .get(&id)
            .ok_or_else(|| AppError::new(ErrorCode::NotFound, format!("task {id}")))?;
        Ok(entry.control.clone())
    }

    pub fn pause(&self, id: TaskId) -> AppResult<()> {
        self.control(id)?.pause()
    }

    pub fn resume(&self, id: TaskId) -> AppResult<()> {
        self.control(id)?.resume()
    }

    /// Direct file-mutating commands share this guard with ordinary tasks.
    pub async fn data_access(&self) -> tokio::sync::OwnedRwLockReadGuard<()> {
        self.data_access.clone().read_owned().await
    }

    /// Cancellation is cooperative: removal waits until work and cleanup finish.
    pub async fn remove(&self, id: TaskId) -> AppResult<()> {
        let finished = {
            let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = map.get(&id) else {
                return Ok(());
            };
            if entry.summary.status.is_terminal() {
                map.remove(&id);
                return Ok(());
            }
            entry.finished.clone()
        };
        self.cancel(id)?;
        loop {
            let notified = finished.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if map.get(&id).is_none_or(|e| e.summary.status.is_terminal()) {
                    map.remove(&id);
                    return Ok(());
                }
            }
            notified.await;
        }
    }

    fn insert(&self, summary: TaskSummary, control: TaskControl) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(
            summary.id,
            Entry {
                summary,
                control,
                finished: Arc::new(tokio::sync::Notify::new()),
                revision: 0,
            },
        );
    }

    fn update_control(&self, id: TaskId, snapshot: ControlSnapshot) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(&id) else {
            return;
        };
        if entry.summary.status.is_terminal() || snapshot.revision <= entry.revision {
            return;
        }
        entry.revision = snapshot.revision;
        entry.summary.status = snapshot.status;
        entry.summary.can_pause = snapshot.can_pause;
        entry.summary.can_cancel = snapshot.can_cancel;
        entry.summary.control_revision = snapshot.revision;
    }

    fn update(&self, event: &TaskEvent) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(&event.id()) else {
            return;
        };
        if entry.summary.status.is_terminal() {
            return;
        }
        match event {
            TaskEvent::Progress {
                done, total, stage, ..
            } => {
                entry.summary.done = *done;
                entry.summary.total = *total;
                entry.summary.stage.clone_from(stage);
            }
            TaskEvent::Finished { error, .. } => {
                entry.revision += 1;
                entry.summary.control_revision = entry.revision;
                entry.summary.status = match error {
                    None => TaskStatus::Succeeded,
                    Some(e) if e.code == ErrorCode::Cancelled => TaskStatus::Cancelled,
                    Some(_) => TaskStatus::Failed,
                };
                entry.control.finish();
                entry.finished.notify_waiters();
            }
            TaskEvent::Started { .. } | TaskEvent::Log { .. } => {}
        }
    }
}

/// `ProgressSink` backed by a Tauri channel + the global registry.
pub struct ChannelSink {
    id: TaskId,
    channel: Channel<TaskEvent>,
    cancel: CancelToken,
    registry: Arc<TaskRegistry>,
    control: TaskControl,
}

impl ProgressSink for ChannelSink {
    fn task_id(&self) -> TaskId {
        self.id
    }

    fn emit(&self, event: TaskEvent) {
        self.registry.update(&event);
        // The window may be gone; the task still runs to completion.
        let _ = self.channel.send(event);
    }

    fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    fn task_control(&self) -> Option<TaskControl> {
        Some(self.control.clone())
    }
}

fn notify(app: &AppHandle, registry: &TaskRegistry) {
    let _ = TasksChangedEvent(registry.list()).emit(app);
}

/// Spawns `work` on the async runtime and returns its id immediately.
pub fn spawn_task<F, Fut>(
    app: &AppHandle,
    registry: &Arc<TaskRegistry>,
    kind: TaskKind,
    title_key: &str,
    channel: Channel<TaskEvent>,
    work: F,
) -> TaskId
where
    F: FnOnce(Arc<ChannelSink>) -> Fut + Send + 'static,
    Fut: Future<Output = AppResult<()>> + Send + 'static,
{
    spawn_task_inner(app, registry, kind, title_key, channel, work, false)
}

/// Runs a maintenance transaction exclusively against all ordinary task work.
pub fn spawn_exclusive_task<F, Fut>(
    app: &AppHandle,
    registry: &Arc<TaskRegistry>,
    kind: TaskKind,
    title_key: &str,
    channel: Channel<TaskEvent>,
    work: F,
) -> TaskId
where
    F: FnOnce(Arc<ChannelSink>) -> Fut + Send + 'static,
    Fut: Future<Output = AppResult<()>> + Send + 'static,
{
    spawn_task_inner(app, registry, kind, title_key, channel, work, true)
}

fn spawn_task_inner<F, Fut>(
    app: &AppHandle,
    registry: &Arc<TaskRegistry>,
    kind: TaskKind,
    title_key: &str,
    channel: Channel<TaskEvent>,
    work: F,
    exclusive: bool,
) -> TaskId
where
    F: FnOnce(Arc<ChannelSink>) -> Fut + Send + 'static,
    Fut: Future<Output = AppResult<()>> + Send + 'static,
{
    let id = TaskId::new();
    let cancel = CancelToken::new();
    let can_pause = !matches!(
        title_key,
        "tasks.backupCreate" | "tasks.backupRestore" | "tasks.storageClean"
    ) && !matches!(
        kind,
        TaskKind::Launch | TaskKind::AppUpdate | TaskKind::AccountLogin | TaskKind::ChatTransfer
    );
    let can_cancel = true;
    let control_app = app.clone();
    let control_registry = registry.clone();
    let control = TaskControl::new(
        cancel.clone(),
        can_pause,
        can_cancel,
        Arc::new(move |snapshot| {
            control_registry.update_control(id, snapshot);
            notify(&control_app, &control_registry);
        }),
    );
    registry.insert(
        TaskSummary {
            id,
            kind,
            title_key: title_key.to_owned(),
            status: TaskStatus::Running,
            done: 0,
            total: None,
            stage: String::new(),
            can_pause,
            can_cancel,
            control_revision: 0,
        },
        control.clone(),
    );
    let sink = Arc::new(ChannelSink {
        id,
        channel,
        cancel,
        registry: registry.clone(),
        control,
    });
    sink.emit(TaskEvent::Started {
        id,
        kind,
        title_key: title_key.to_owned(),
    });
    notify(app, registry);

    let app = app.clone();
    let registry = registry.clone();
    tauri::async_runtime::spawn(async move {
        let result = async {
            sink.checkpoint().await?;
            let access = registry.data_access.clone();
            let _guard = if exclusive {
                let guard = tokio::select! {
                    () = sink.cancel.cancelled() => return Err(AppError::new(ErrorCode::Cancelled, "cancelled by user")),
                    guard = access.write_owned() => guard,
                };
                (None, Some(guard))
            } else {
                let guard = tokio::select! {
                    () = sink.cancel.cancelled() => return Err(AppError::new(ErrorCode::Cancelled, "cancelled by user")),
                    guard = access.read_owned() => guard,
                };
                (Some(guard), None)
            };
            sink.checkpoint().await?;
            work(sink.clone()).await
        }.await;
        let error = result.err();
        sink.emit(TaskEvent::Finished { id, error });
        notify(&app, &registry);
    });
    id
}
