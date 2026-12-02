use std::sync::{Arc, Mutex};

use lc_types::task::TaskStatus;
use lc_types::{AppError, AppResult, ErrorCode};
use tokio::sync::Notify;

use crate::CancelToken;

/// A versioned control update; observers must ignore older revisions.
#[derive(Clone, Copy)]
pub struct ControlSnapshot {
    pub status: TaskStatus,
    pub can_pause: bool,
    pub can_cancel: bool,
    pub revision: u64,
}

struct State {
    snapshot: ControlSnapshot,
    requested: bool,
    finished: bool,
}

/// Called with every control update; must ignore older revisions.
pub type ControlObserver = Arc<dyn Fn(ControlSnapshot) + Send + Sync>;

struct Inner {
    state: Mutex<State>,
    cancel: CancelToken,
    wake: Notify,
    observer: Mutex<Option<ControlObserver>>,
}

/// Cooperative task control. Paused is acknowledged only at an async safe point.
#[derive(Clone)]
pub struct TaskControl(Arc<Inner>);

impl TaskControl {
    pub fn new(
        cancel: CancelToken,
        can_pause: bool,
        can_cancel: bool,
        observer: ControlObserver,
    ) -> Self {
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                snapshot: ControlSnapshot {
                    status: TaskStatus::Running,
                    can_pause,
                    can_cancel,
                    revision: 0,
                },
                requested: false,
                finished: false,
            }),
            cancel,
            wake: Notify::new(),
            observer: Mutex::new(Some(observer)),
        }))
    }

    fn publish(&self, snapshot: ControlSnapshot) {
        let observer = self
            .0
            .observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(observer) = observer {
            observer(snapshot);
        }
    }

    pub fn pause(&self) -> AppResult<()> {
        let next = {
            let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.finished || !s.snapshot.can_pause || self.0.cancel.is_cancelled() {
                return Err(AppError::new(
                    ErrorCode::Conflict,
                    "task cannot pause in this phase",
                ));
            }
            if s.requested {
                return Ok(());
            }
            s.requested = true;
            s.snapshot.status = TaskStatus::Pausing;
            s.snapshot.revision += 1;
            s.snapshot
        };
        self.publish(next);
        Ok(())
    }

    pub fn resume(&self) -> AppResult<()> {
        let next = {
            let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.finished || self.0.cancel.is_cancelled() {
                return Err(AppError::new(
                    ErrorCode::Conflict,
                    "task has already stopped",
                ));
            }
            s.requested = false;
            s.snapshot.status = TaskStatus::Running;
            s.snapshot.revision += 1;
            s.snapshot
        };
        self.0.wake.notify_waiters();
        self.publish(next);
        Ok(())
    }

    pub fn cancel(&self) -> AppResult<()> {
        let next = {
            let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.finished {
                return Ok(());
            }
            if !s.snapshot.can_cancel {
                return Err(AppError::new(
                    ErrorCode::Conflict,
                    "task cannot stop in this phase",
                ));
            }
            self.0.cancel.cancel();
            s.requested = false;
            s.snapshot.status = TaskStatus::Cancelling;
            s.snapshot.revision += 1;
            s.snapshot
        };
        self.0.wake.notify_waiters();
        self.publish(next);
        Ok(())
    }

    /// Disable controls before an irreversible step, while checking cancellation.
    pub fn begin_irreversible(&self) -> AppResult<()> {
        let next = {
            let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            if self.0.cancel.is_cancelled() {
                return Err(AppError::new(ErrorCode::Cancelled, "cancelled by user"));
            }
            s.requested = false;
            s.snapshot.can_pause = false;
            s.snapshot.can_cancel = false;
            s.snapshot.status = TaskStatus::Running;
            s.snapshot.revision += 1;
            s.snapshot
        };
        self.0.wake.notify_waiters();
        self.publish(next);
        Ok(())
    }

    pub fn finish(&self) {
        let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        s.finished = true;
        self.0
            .observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        s.requested = false;
        self.0.wake.notify_waiters();
    }

    pub async fn checkpoint(&self) -> AppResult<()> {
        loop {
            let wake = self.0.wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();
            let update = {
                let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                if self.0.cancel.is_cancelled() {
                    return Err(AppError::new(ErrorCode::Cancelled, "cancelled by user"));
                }
                if !s.requested || s.finished {
                    return Ok(());
                }
                if s.snapshot.status != TaskStatus::Paused {
                    s.snapshot.status = TaskStatus::Paused;
                    s.snapshot.revision += 1;
                    Some(s.snapshot)
                } else {
                    None
                }
            };
            if let Some(update) = update {
                self.publish(update);
            }
            tokio::select! {
                () = self.0.cancel.cancelled() => {},
                () = wake => {},
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pause_waits_for_checkpoint_and_cancel_wakes_it() {
        let states = Arc::new(Mutex::new(Vec::new()));
        let out = states.clone();
        let c = TaskControl::new(
            CancelToken::new(),
            true,
            true,
            Arc::new(move |s| out.lock().unwrap().push(s.status)),
        );
        c.pause().unwrap();
        assert_eq!(*states.lock().unwrap(), vec![TaskStatus::Pausing]);
        let waiter = c.clone();
        let task = tokio::spawn(async move { waiter.checkpoint().await });
        tokio::task::yield_now().await;
        assert!(!task.is_finished());
        c.cancel().unwrap();
        assert_eq!(task.await.unwrap().unwrap_err().code, ErrorCode::Cancelled);
    }

    #[tokio::test]
    async fn resume_and_irreversible_phase_are_safe() {
        let c = TaskControl::new(CancelToken::new(), true, true, Arc::new(|_| {}));
        c.pause().unwrap();
        c.resume().unwrap();
        c.checkpoint().await.unwrap();
        c.begin_irreversible().unwrap();
        assert!(c.pause().is_err());
        assert!(c.cancel().is_err());
    }
}
