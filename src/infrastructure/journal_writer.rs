use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    domain::{runtime::JournalHealthMetrics, session::GameSession},
    infrastructure::session_journal::{JournalError, JournalPersistence, SessionJournal},
};

enum JournalCommand {
    CriticalCheckpoint {
        snapshot: GameSession,
        ack: mpsc::Sender<Result<PathBuf, String>>,
    },
    InformationalCheckpoint {
        snapshot: GameSession,
    },
    Flush {
        ack: mpsc::Sender<Result<(), String>>,
    },
    Shutdown {
        ack: mpsc::Sender<()>,
    },
}

#[derive(Debug, Clone)]
pub enum JournalWriterFault {
    Delay(Duration),
    FailNext(String),
    Exit,
}

#[derive(Default)]
struct Health {
    queue_len: AtomicUsize,
    critical_pending: AtomicUsize,
    informational_coalesced: AtomicU64,
    last_persisted_sequence: AtomicU64,
    write_duration_ms: AtomicU64,
    flush_failures: AtomicU64,
}

#[derive(Clone)]
pub struct JournalWriterHandle {
    critical_sender: SyncSender<JournalCommand>,
    informational_sender: SyncSender<JournalCommand>,
    health: Arc<Health>,
    timeout: Duration,
    join: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
}

impl JournalWriterHandle {
    pub fn start(
        journal: SessionJournal,
        session_id: &str,
        capacity: usize,
        timeout: Duration,
    ) -> Result<Self, JournalError> {
        Self::start_with_faults(journal, session_id, capacity, timeout, VecDeque::new())
    }

    pub fn start_with_faults(
        journal: SessionJournal,
        session_id: &str,
        capacity: usize,
        timeout: Duration,
        faults: VecDeque<JournalWriterFault>,
    ) -> Result<Self, JournalError> {
        let last_sequence = journal.last_sequence(session_id)?.unwrap_or(0);
        let (critical_sender, critical_receiver) = mpsc::sync_channel(capacity.max(1));
        let (informational_sender, informational_receiver) = mpsc::sync_channel(capacity.max(1));
        let health = Arc::new(Health::default());
        health
            .last_persisted_sequence
            .store(last_sequence, Ordering::Release);
        let worker_health = health.clone();
        let join = thread::Builder::new()
            .name("fenrir-journal-writer".to_owned())
            .spawn(move || {
                writer_loop(
                    journal,
                    critical_receiver,
                    informational_receiver,
                    worker_health,
                    faults,
                    last_sequence,
                )
            })
            .map_err(|source| JournalError::Io {
                path: PathBuf::from("<journal-writer-thread>"),
                source,
            })?;
        Ok(Self {
            critical_sender,
            informational_sender,
            health,
            timeout,
            join: Arc::new(Mutex::new(Some(join))),
        })
    }

    pub fn informational_checkpoint(&self, snapshot: GameSession) {
        match self
            .informational_sender
            .try_send(JournalCommand::InformationalCheckpoint { snapshot })
        {
            Ok(()) => {
                self.health.queue_len.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Full(_)) => {
                self.health
                    .informational_coalesced
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {
                self.health.flush_failures.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn flush(&self) -> Result<(), JournalError> {
        let (ack, reply) = mpsc::channel();
        self.send_critical_command(JournalCommand::Flush { ack })?;
        reply
            .recv_timeout(self.timeout)
            .map_err(|_| writer_error("journal flush timed out"))?
            .map_err(writer_error)
    }

    pub fn shutdown(&self) -> Result<(), JournalError> {
        self.flush()?;
        let (ack, reply) = mpsc::channel();
        self.send_critical_command(JournalCommand::Shutdown { ack })?;
        reply
            .recv_timeout(self.timeout)
            .map_err(|_| writer_error("journal shutdown timed out"))?;
        if let Some(join) = self.join.lock().expect("journal join mutex").take() {
            join.join()
                .map_err(|_| writer_error("journal writer panicked"))?;
        }
        Ok(())
    }

    pub fn health(&self) -> JournalHealthMetrics {
        JournalHealthMetrics {
            queue_len: self.health.queue_len.load(Ordering::Relaxed),
            critical_pending: self.health.critical_pending.load(Ordering::Relaxed),
            informational_coalesced: self.health.informational_coalesced.load(Ordering::Relaxed),
            last_persisted_sequence: self.health.last_persisted_sequence.load(Ordering::Acquire),
            write_duration_ms: self.health.write_duration_ms.load(Ordering::Relaxed),
            flush_failures: self.health.flush_failures.load(Ordering::Relaxed),
        }
    }

    fn critical_checkpoint(&self, snapshot: GameSession) -> Result<PathBuf, JournalError> {
        let (ack, reply) = mpsc::channel();
        self.health.critical_pending.fetch_add(1, Ordering::Relaxed);
        let send = self.send_critical_command(JournalCommand::CriticalCheckpoint { snapshot, ack });
        if let Err(error) = send {
            self.health.critical_pending.fetch_sub(1, Ordering::Relaxed);
            return Err(error);
        }
        let result = match reply.recv_timeout(self.timeout) {
            Ok(result) => result.map_err(writer_error),
            Err(_) => Err(writer_error("critical checkpoint timed out")),
        };
        self.health.critical_pending.fetch_sub(1, Ordering::Relaxed);
        result
    }

    fn send_critical_command(&self, mut command: JournalCommand) -> Result<(), JournalError> {
        let deadline = Instant::now() + self.timeout;
        loop {
            match self.critical_sender.try_send(command) {
                Ok(()) => {
                    self.health.queue_len.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                Err(TrySendError::Full(returned)) if Instant::now() < deadline => {
                    command = returned;
                    thread::sleep(Duration::from_millis(1));
                }
                Err(TrySendError::Full(_)) => return Err(writer_error("journal queue timed out")),
                Err(TrySendError::Disconnected(_)) => {
                    return Err(writer_error("journal writer stopped unexpectedly"));
                }
            }
        }
    }
}

impl JournalPersistence for JournalWriterHandle {
    fn persist(&self, session: &GameSession) -> Result<PathBuf, JournalError> {
        self.critical_checkpoint(session.clone())
    }
}

fn writer_loop(
    journal: SessionJournal,
    critical_receiver: Receiver<JournalCommand>,
    informational_receiver: Receiver<JournalCommand>,
    health: Arc<Health>,
    mut faults: VecDeque<JournalWriterFault>,
    mut sequence: u64,
) {
    loop {
        let command = match critical_receiver.try_recv() {
            Ok(command) => command,
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => match informational_receiver.try_recv() {
                Ok(command) => command,
                Err(mpsc::TryRecvError::Disconnected) => {
                    match critical_receiver.recv_timeout(Duration::from_millis(2)) {
                        Ok(command) => command,
                        Err(_) => break,
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    match critical_receiver.recv_timeout(Duration::from_millis(2)) {
                        Ok(command) => command,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            },
        };
        health.queue_len.fetch_sub(1, Ordering::Relaxed);
        match faults.pop_front() {
            Some(JournalWriterFault::Delay(duration)) => thread::sleep(duration),
            Some(JournalWriterFault::FailNext(error)) => {
                health.flush_failures.fetch_add(1, Ordering::Relaxed);
                reply_failure(command, error);
                continue;
            }
            Some(JournalWriterFault::Exit) => break,
            None => {}
        }
        match command {
            JournalCommand::CriticalCheckpoint { snapshot, ack } => {
                let started = Instant::now();
                let requested = sequence.saturating_add(1);
                let result = journal
                    .save_checkpoint(requested, &snapshot)
                    .map_err(|error| error.to_string());
                health.write_duration_ms.store(
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    Ordering::Relaxed,
                );
                if result.is_ok() {
                    sequence = requested;
                    health
                        .last_persisted_sequence
                        .store(sequence, Ordering::Release);
                } else {
                    sequence = journal
                        .last_sequence(&snapshot.id)
                        .ok()
                        .flatten()
                        .unwrap_or(sequence);
                    health
                        .last_persisted_sequence
                        .store(sequence, Ordering::Release);
                    health.flush_failures.fetch_add(1, Ordering::Relaxed);
                }
                let _ = ack.send(result);
            }
            JournalCommand::InformationalCheckpoint { snapshot } => {
                let started = Instant::now();
                let requested = sequence.saturating_add(1);
                if journal.save_checkpoint(requested, &snapshot).is_ok() {
                    sequence = requested;
                    health
                        .last_persisted_sequence
                        .store(sequence, Ordering::Release);
                } else {
                    sequence = journal
                        .last_sequence(&snapshot.id)
                        .ok()
                        .flatten()
                        .unwrap_or(sequence);
                    health
                        .last_persisted_sequence
                        .store(sequence, Ordering::Release);
                    health.flush_failures.fetch_add(1, Ordering::Relaxed);
                }
                health.write_duration_ms.store(
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    Ordering::Relaxed,
                );
            }
            JournalCommand::Flush { ack } => {
                let _ = ack.send(Ok(()));
            }
            JournalCommand::Shutdown { ack } => {
                let _ = ack.send(());
                break;
            }
        }
    }
}

fn reply_failure(command: JournalCommand, error: String) {
    match command {
        JournalCommand::CriticalCheckpoint { ack, .. } => {
            let _ = ack.send(Err(error));
        }
        JournalCommand::Flush { ack } => {
            let _ = ack.send(Err(error));
        }
        JournalCommand::Shutdown { ack } => {
            let _ = ack.send(());
        }
        JournalCommand::InformationalCheckpoint { .. } => {}
    }
}

fn writer_error(message: impl Into<String>) -> JournalError {
    JournalError::Corrupted(format!("journal writer: {}", message.into()))
}
