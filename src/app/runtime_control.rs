use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};

use tokio::sync::{mpsc, watch};

use crate::domain::runtime::{RuntimeEvent, RuntimeState, ShutdownReason};

#[derive(Debug, Clone)]
pub struct RuntimeController {
    inner: Arc<ControllerInner>,
}

#[derive(Debug)]
struct ControllerInner {
    state: Mutex<RuntimeState>,
    reason: Mutex<Option<ShutdownReason>>,
    shutdown: watch::Sender<Option<ShutdownReason>>,
}

impl Default for RuntimeController {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeController {
    pub fn new() -> Self {
        let (shutdown, _) = watch::channel(None);
        Self {
            inner: Arc::new(ControllerInner {
                state: Mutex::new(RuntimeState::Initializing),
                reason: Mutex::new(None),
                shutdown,
            }),
        }
    }

    pub fn state(&self) -> RuntimeState {
        *self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn transition(&self, next: RuntimeState) -> bool {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let allowed = matches!(
            (*state, next),
            (RuntimeState::Initializing, RuntimeState::Attaching)
                | (RuntimeState::Initializing, RuntimeState::Running)
                | (RuntimeState::Attaching, RuntimeState::Running)
                | (
                    RuntimeState::Initializing | RuntimeState::Attaching | RuntimeState::Running,
                    RuntimeState::Finalizing
                )
                | (
                    RuntimeState::Finalizing,
                    RuntimeState::Finalized | RuntimeState::Failed
                )
        );
        if allowed {
            *state = next;
        }
        allowed
    }

    pub fn request_shutdown(&self, reason: ShutdownReason) -> bool {
        let mut first = self
            .inner
            .reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if first.is_some() {
            return false;
        }
        if !self.transition(RuntimeState::Finalizing) {
            return false;
        }
        *first = Some(reason.clone());
        self.inner.shutdown.send_replace(Some(reason));
        true
    }

    pub fn first_shutdown_reason(&self) -> Option<ShutdownReason> {
        self.inner
            .reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn accepts_mutations(&self) -> bool {
        matches!(
            self.state(),
            RuntimeState::Initializing | RuntimeState::Attaching | RuntimeState::Running
        )
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<Option<ShutdownReason>> {
        self.inner.shutdown.subscribe()
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeEventSender {
    sender: mpsc::Sender<RuntimeEvent>,
    controller: RuntimeController,
    metrics_pending: Arc<AtomicBool>,
    membership_pending: Arc<AtomicBool>,
    rescan_pending: Arc<AtomicBool>,
    coalesced: Arc<AtomicU64>,
}

impl RuntimeEventSender {
    pub fn bounded(
        capacity: usize,
        controller: RuntimeController,
    ) -> (Self, mpsc::Receiver<RuntimeEvent>) {
        let (sender, receiver) = mpsc::channel(capacity);
        (
            Self {
                sender,
                controller,
                metrics_pending: Arc::new(AtomicBool::new(false)),
                membership_pending: Arc::new(AtomicBool::new(false)),
                rescan_pending: Arc::new(AtomicBool::new(false)),
                coalesced: Arc::new(AtomicU64::new(0)),
            },
            receiver,
        )
    }

    pub fn send(&self, event: RuntimeEvent) -> bool {
        if let RuntimeEvent::ShutdownRequested(reason) = event {
            return self.controller.request_shutdown(reason);
        }
        let flag = match &event {
            RuntimeEvent::MetricsUpdated => Some(&self.metrics_pending),
            RuntimeEvent::MembershipChanged => Some(&self.membership_pending),
            RuntimeEvent::RescanRequired => Some(&self.rescan_pending),
            RuntimeEvent::ProcessExited(_) | RuntimeEvent::ShutdownRequested(_) => None,
        };
        if flag.is_some_and(|flag| flag.swap(true, Ordering::AcqRel)) {
            self.coalesced.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        match self.sender.try_send(event) {
            Ok(()) => true,
            Err(_) => {
                if let Some(flag) = flag {
                    flag.store(false, Ordering::Release);
                }
                self.coalesced.fetch_add(1, Ordering::Relaxed);
                self.rescan_pending.store(true, Ordering::Release);
                false
            }
        }
    }

    pub fn consumed(&self, event: &RuntimeEvent) {
        match event {
            RuntimeEvent::MetricsUpdated => self.metrics_pending.store(false, Ordering::Release),
            RuntimeEvent::MembershipChanged => {
                self.membership_pending.store(false, Ordering::Release)
            }
            RuntimeEvent::RescanRequired => self.rescan_pending.store(false, Ordering::Release),
            _ => {}
        }
    }

    pub fn coalesced_count(&self) -> u64 {
        self.coalesced.load(Ordering::Relaxed)
    }
    pub fn queue_len(&self) -> usize {
        self.sender.max_capacity() - self.sender.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::{RuntimeController, RuntimeEventSender};
    use crate::domain::runtime::{RuntimeEvent, RuntimeState, ShutdownReason};
    use std::sync::{Arc, Barrier};

    #[test]
    fn only_first_shutdown_enters_finalizing() {
        let controller = RuntimeController::new();
        assert!(controller.transition(RuntimeState::Running));
        assert!(controller.request_shutdown(ShutdownReason::GameExited));
        assert!(!controller.request_shutdown(ShutdownReason::SigTerm));
        assert_eq!(
            controller.first_shutdown_reason(),
            Some(ShutdownReason::GameExited)
        );
        assert_eq!(controller.state(), RuntimeState::Finalizing);
        assert!(!controller.accepts_mutations());
    }

    #[test]
    fn simultaneous_game_exit_and_sigterm_choose_one_reason() {
        let controller = RuntimeController::new();
        assert!(controller.transition(RuntimeState::Running));
        let barrier = Arc::new(Barrier::new(3));
        let left = controller.clone();
        let left_barrier = barrier.clone();
        let game = std::thread::spawn(move || {
            left_barrier.wait();
            left.request_shutdown(ShutdownReason::GameExited)
        });
        let right = controller.clone();
        let right_barrier = barrier.clone();
        let signal = std::thread::spawn(move || {
            right_barrier.wait();
            right.request_shutdown(ShutdownReason::SigTerm)
        });
        barrier.wait();
        let winners = usize::from(game.join().expect("game thread"))
            + usize::from(signal.join().expect("signal thread"));
        assert_eq!(winners, 1);
        assert_eq!(controller.state(), RuntimeState::Finalizing);
    }

    #[tokio::test]
    async fn shutdown_is_preserved_when_event_queue_is_full() {
        let controller = RuntimeController::new();
        assert!(controller.transition(RuntimeState::Running));
        let (events, _receiver) = RuntimeEventSender::bounded(1, controller.clone());
        assert!(events.send(RuntimeEvent::MetricsUpdated));
        assert!(!events.send(RuntimeEvent::MembershipChanged));
        assert!(events.send(RuntimeEvent::ShutdownRequested(ShutdownReason::SigInt)));
        assert_eq!(
            controller.first_shutdown_reason(),
            Some(ShutdownReason::SigInt)
        );
    }

    #[tokio::test]
    async fn repeated_events_are_coalesced() {
        let controller = RuntimeController::new();
        let (events, mut receiver) = RuntimeEventSender::bounded(2, controller);
        assert!(events.send(RuntimeEvent::MetricsUpdated));
        assert!(!events.send(RuntimeEvent::MetricsUpdated));
        let received = receiver.recv().await.expect("event");
        events.consumed(&received);
        assert!(events.send(RuntimeEvent::MetricsUpdated));
        assert_eq!(events.coalesced_count(), 1);
    }
}
