use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

use crate::{
    config::{MemoryProtectionConfig, MemoryProtectionMode},
    domain::{
        environment::CompatibilityMode,
        memory_protection::{
            build_memory_protection_plan, MemoryProtectionInputs, MemoryProtectionPlan,
            MemoryProtectionRecommendation,
        },
        session::{
            unix_seconds, AppliedActionRecord, GameSession, MemoryLowRestoreStatus, PlannedAction,
            SessionLifecycle, SessionMode,
        },
    },
    infrastructure::session_journal::JournalPersistence,
};

pub trait MemoryLowStore: Send + Sync {
    fn read(&self, path: &Path) -> Result<u64>;
    fn write(&self, path: &Path, value: u64) -> Result<()>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FsMemoryLowStore;

impl MemoryLowStore for FsMemoryLowStore {
    fn read(&self, path: &Path) -> Result<u64> {
        validate_control_file(path)?;
        let source = fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        source
            .trim()
            .parse::<u64>()
            .with_context(|| format!("invalid numeric memory.low in {}", path.display()))
    }

    fn write(&self, path: &Path, value: u64) -> Result<()> {
        validate_control_file(path)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .open(path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        file.write_all(value.to_string().as_bytes())
            .with_context(|| format!("failed to write {}", path.display()))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MemoryWriteGates {
    pub compatibility: CompatibilityMode,
    pub runtime_active: bool,
    pub session_lock_held: bool,
    pub telemetry_healthy: bool,
    pub session_cgroup_validated: bool,
}

pub struct MemoryProtectionExecutor<'a> {
    config: &'a MemoryProtectionConfig,
    journal: &'a dyn JournalPersistence,
    store: &'a dyn MemoryLowStore,
}

impl<'a> MemoryProtectionExecutor<'a> {
    pub fn new(
        config: &'a MemoryProtectionConfig,
        journal: &'a dyn JournalPersistence,
        store: &'a dyn MemoryLowStore,
    ) -> Self {
        Self {
            config,
            journal,
            store,
        }
    }

    pub fn apply(
        &self,
        session: &mut GameSession,
        inputs: &MemoryProtectionInputs,
        gates: MemoryWriteGates,
        shutdown_started: impl Fn() -> bool,
    ) -> Result<MemoryProtectionPlan> {
        let path = memory_low_path(session)?;
        let current = self.store.read(&path)?;
        let mut fresh_inputs = inputs.clone();
        fresh_inputs.current_low_bytes = current;
        fresh_inputs.original_low_bytes = session
            .memory_protection
            .original_low_bytes
            .unwrap_or(current);
        let (presented_plan, recommendation) =
            build_memory_protection_plan(self.config, &fresh_inputs);
        validate_apply_gates(
            self.config,
            session,
            gates,
            &presented_plan,
            &recommendation,
        )?;

        session.memory_protection.original_low_bytes = Some(fresh_inputs.original_low_bytes);
        session.memory_protection.pending_target_bytes = Some(presented_plan.suggested_low_bytes);
        session.memory_protection.restore_status = MemoryLowRestoreStatus::Pending;
        self.persist(session, "before memory.low write")?;

        if shutdown_started() {
            bail!("shutdown started before memory.low write");
        }
        let revalidated_current = self.store.read(&path)?;
        if revalidated_current != presented_plan.current_low_bytes {
            bail!("memory.low changed during revalidation; refusing write");
        }
        fresh_inputs.current_low_bytes = revalidated_current;
        let (revalidated_plan, revalidated_recommendation) =
            build_memory_protection_plan(self.config, &fresh_inputs);
        validate_apply_gates(
            self.config,
            session,
            gates,
            &revalidated_plan,
            &revalidated_recommendation,
        )?;
        if revalidated_plan.suggested_low_bytes != presented_plan.suggested_low_bytes {
            bail!("memory.low plan changed during revalidation; refusing write");
        }
        if shutdown_started() {
            bail!("shutdown started during memory.low revalidation");
        }

        self.store
            .write(&path, revalidated_plan.suggested_low_bytes)?;
        let confirmed = self.store.read(&path)?;
        if confirmed != revalidated_plan.suggested_low_bytes {
            session.memory_protection.errors.push(format!(
                "memory.low verification diverged: expected {}, found {confirmed}",
                revalidated_plan.suggested_low_bytes
            ));
            let _ = self.persist(session, "after divergent memory.low write");
            bail!("memory.low verification diverged after write");
        }
        session.memory_protection.applied_low_bytes = Some(confirmed);
        session.memory_protection.pending_target_bytes = None;
        session.memory_protection.last_adjustment_unix_seconds = Some(unix_seconds());
        session.applied_actions.push(AppliedActionRecord {
            action: PlannedAction::WriteValue {
                path,
                value: confirmed.to_string(),
            },
            applied_unix_seconds: unix_seconds(),
        });
        self.persist(session, "after verified memory.low write")?;
        Ok(revalidated_plan)
    }

    pub fn restore(
        &self,
        session: &mut GameSession,
        gates: MemoryWriteGates,
        shutdown_started: impl Fn() -> bool,
    ) -> Result<MemoryLowRestoreStatus> {
        validate_restore_gates(self.config, session, gates)?;
        let Some(original) = session.memory_protection.original_low_bytes else {
            session.memory_protection.restore_status = MemoryLowRestoreStatus::NotRequired;
            return Ok(MemoryLowRestoreStatus::NotRequired);
        };
        let path = memory_low_path(session)?;
        let current = match self.store.read(&path) {
            Ok(value) => value,
            Err(error) => {
                session.memory_protection.restore_status = MemoryLowRestoreStatus::Partial;
                session.memory_protection.errors.push(error.to_string());
                self.persist(session, "after unavailable memory.low during restore")?;
                return Err(error);
            }
        };
        if current == original {
            session.memory_protection.applied_low_bytes = None;
            session.memory_protection.pending_target_bytes = None;
            session.memory_protection.restore_status = MemoryLowRestoreStatus::Complete;
            self.persist(session, "after confirming memory.low already restored")?;
            return Ok(MemoryLowRestoreStatus::Complete);
        }
        let owned = session.memory_protection.applied_low_bytes == Some(current)
            || session.memory_protection.pending_target_bytes == Some(current);
        if !owned {
            session.memory_protection.restore_status =
                MemoryLowRestoreStatus::RefusedExternalChange;
            session.memory_protection.errors.push(format!(
                "memory.low changed externally to {current}; Fenrir expected {:?}",
                session
                    .memory_protection
                    .applied_low_bytes
                    .or(session.memory_protection.pending_target_bytes)
            ));
            self.persist(session, "after refusing external memory.low change")?;
            bail!("memory.low was changed externally; refusing to overwrite it");
        }
        session.memory_protection.restore_status = MemoryLowRestoreStatus::Pending;
        self.persist(session, "before memory.low restore")?;
        if shutdown_started() {
            bail!("shutdown interrupted memory.low restore before write");
        }
        if self.store.read(&path)? != current {
            bail!("memory.low changed during restore revalidation");
        }
        self.store.write(&path, original)?;
        let confirmed = self.store.read(&path)?;
        if confirmed != original {
            session.memory_protection.restore_status = MemoryLowRestoreStatus::Partial;
            session.memory_protection.errors.push(format!(
                "memory.low restore verification diverged: expected {original}, found {confirmed}"
            ));
            self.persist(session, "after divergent memory.low restore")?;
            bail!("memory.low restore verification diverged");
        }
        session.memory_protection.applied_low_bytes = None;
        session.memory_protection.pending_target_bytes = None;
        session.memory_protection.last_adjustment_unix_seconds = Some(unix_seconds());
        session.memory_protection.restore_status = MemoryLowRestoreStatus::Complete;
        self.persist(session, "after verified memory.low restore")?;
        Ok(MemoryLowRestoreStatus::Complete)
    }

    fn persist(&self, session: &GameSession, phase: &str) -> Result<()> {
        self.journal
            .persist(session)
            .with_context(|| format!("critical journal checkpoint {phase} failed"))?;
        Ok(())
    }
}

fn validate_apply_gates(
    config: &MemoryProtectionConfig,
    session: &GameSession,
    gates: MemoryWriteGates,
    plan: &MemoryProtectionPlan,
    recommendation: &MemoryProtectionRecommendation,
) -> Result<()> {
    if gates.compatibility != CompatibilityMode::Full {
        bail!("memory.low active mode requires compatibility profile Full");
    }
    if !gates.runtime_active || session.mode != SessionMode::Active {
        bail!("memory.low active mode requires an active runtime and active session");
    }
    if session.lifecycle != SessionLifecycle::Running {
        bail!("memory.low writes require session lifecycle Running");
    }
    if !gates.session_lock_held {
        bail!("memory.low write requires the session lock");
    }
    if !gates.session_cgroup_validated {
        bail!("memory.low write requires a validated session cgroup");
    }
    if !gates.telemetry_healthy || !config.enabled {
        bail!("memory.low write requires enabled protection and healthy essential telemetry");
    }
    if config.mode != MemoryProtectionMode::Active || !config.experimental.allow_memory_low_write {
        bail!("memory.low active mode requires mode='active' and allow_memory_low_write=true");
    }
    if !plan.applicable
        || !matches!(
            recommendation,
            MemoryProtectionRecommendation::IncreaseLow { .. }
        )
    {
        bail!(
            "memory.low plan does not authorize an increase: {}",
            plan.reason
        );
    }
    Ok(())
}

fn validate_restore_gates(
    config: &MemoryProtectionConfig,
    session: &GameSession,
    gates: MemoryWriteGates,
) -> Result<()> {
    if gates.compatibility != CompatibilityMode::Full
        || !gates.runtime_active
        || session.mode != SessionMode::Active
        || !gates.session_lock_held
        || !gates.session_cgroup_validated
        || !config.experimental.allow_memory_low_write
    {
        bail!("memory.low restore failed closed because active safety gates are incomplete");
    }
    Ok(())
}

fn memory_low_path(session: &GameSession) -> Result<PathBuf> {
    let metadata = session.cgroup_path.symlink_metadata().with_context(|| {
        format!(
            "session cgroup {} is unavailable",
            session.cgroup_path.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("session cgroup path is not a safe directory");
    }
    Ok(session.cgroup_path.join("memory.low"))
}

fn validate_control_file(path: &Path) -> Result<()> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("refusing unsafe memory.low control file {}", path.display());
    }
    Ok(())
}
