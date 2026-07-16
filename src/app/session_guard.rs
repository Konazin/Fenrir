use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use tokio::sync::{Mutex, Notify};

use crate::domain::session::RollbackStatus;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizationResult {
    pub rollback_status: Option<RollbackStatus>,
    pub error: Option<String>,
}

impl FinalizationResult {
    pub fn completed(status: RollbackStatus) -> Self {
        Self {
            rollback_status: Some(status),
            error: None,
        }
    }

    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            rollback_status: None,
            error: Some(error.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalizationAttempt {
    Executed(FinalizationResult),
    Joined(FinalizationResult),
    AlreadyFinished(FinalizationResult),
}

#[derive(Debug, Clone)]
pub struct SessionFinalizer {
    inner: Arc<FinalizerInner>,
}

#[derive(Debug)]
pub struct SessionGuard {
    finalizer: SessionFinalizer,
    explicitly_finished: bool,
    abandoned: Arc<AtomicBool>,
}

impl Default for SessionGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionGuard {
    pub fn new() -> Self {
        Self {
            finalizer: SessionFinalizer::new(),
            explicitly_finished: false,
            abandoned: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn finalizer(&self) -> SessionFinalizer {
        self.finalizer.clone()
    }

    pub fn mark_finished(&mut self) {
        self.explicitly_finished = true;
    }

    pub fn abandonment_flag(&self) -> Arc<AtomicBool> {
        self.abandoned.clone()
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if !self.explicitly_finished {
            self.abandoned.store(true, Ordering::Release);
        }
    }
}

#[derive(Debug)]
struct FinalizerInner {
    state: Mutex<FinalizerState>,
    finished: Notify,
}

#[derive(Debug, Clone)]
enum FinalizerState {
    Pending,
    Running,
    Finished(FinalizationResult),
}

impl Default for SessionFinalizer {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionFinalizer {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(FinalizerInner {
                state: Mutex::new(FinalizerState::Pending),
                finished: Notify::new(),
            }),
        }
    }

    pub async fn finalize<F, Fut>(&self, operation: F) -> FinalizationAttempt
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = FinalizationResult>,
    {
        let should_execute = {
            let mut state = self.inner.state.lock().await;
            match &*state {
                FinalizerState::Pending => {
                    *state = FinalizerState::Running;
                    true
                }
                FinalizerState::Running => false,
                FinalizerState::Finished(result) => {
                    return FinalizationAttempt::AlreadyFinished(result.clone());
                }
            }
        };

        if should_execute {
            let result = operation().await;
            let mut state = self.inner.state.lock().await;
            *state = FinalizerState::Finished(result.clone());
            drop(state);
            self.inner.finished.notify_waiters();
            FinalizationAttempt::Executed(result)
        } else {
            loop {
                let notified = self.inner.finished.notified();
                if let FinalizerState::Finished(result) = &*self.inner.state.lock().await {
                    return FinalizationAttempt::Joined(result.clone());
                }
                notified.await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use super::{FinalizationAttempt, FinalizationResult, SessionFinalizer, SessionGuard};
    use crate::domain::session::RollbackStatus;

    #[tokio::test]
    async fn concurrent_finalization_executes_rollback_once() {
        let finalizer = SessionFinalizer::new();
        let executions = Arc::new(AtomicUsize::new(0));
        let first = finalizer.clone();
        let second = finalizer.clone();
        let first_count = executions.clone();
        let second_count = executions.clone();

        let (left, right) = tokio::join!(
            first.finalize(|| async move {
                first_count.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                FinalizationResult::completed(RollbackStatus::Complete)
            }),
            second.finalize(|| async move {
                second_count.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                FinalizationResult::completed(RollbackStatus::Complete)
            })
        );

        assert_eq!(executions.load(Ordering::SeqCst), 1);
        assert!(matches!(
            (&left, &right),
            (
                FinalizationAttempt::Executed(_),
                FinalizationAttempt::Joined(_)
            ) | (
                FinalizationAttempt::Joined(_),
                FinalizationAttempt::Executed(_)
            )
        ));
        let repeated = finalizer
            .finalize(|| async { FinalizationResult::failed("must not execute") })
            .await;
        assert!(matches!(repeated, FinalizationAttempt::AlreadyFinished(_)));
    }

    #[test]
    fn drop_marks_abandonment_without_starting_async_rollback() {
        let flag = {
            let guard = SessionGuard::new();
            let flag = guard.abandonment_flag();
            assert!(!flag.load(Ordering::Acquire));
            flag
        };
        assert!(flag.load(Ordering::Acquire));
    }
}
