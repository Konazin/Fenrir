use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};

use crate::{
    config::CgroupConfig,
    domain::{
        cgroup::CgroupCapabilities,
        process::ProcessMetrics,
        session::{
            GameSession, PlannedAction, SessionLifecycle, SessionMode, SessionPlan, SessionProcess,
        },
    },
    infrastructure::{
        procfs::{ProcessCollector, ProcessDetails},
        session_journal::generate_session_id,
    },
};

pub fn build_session_plan(
    collector: &ProcessCollector,
    process: &ProcessMetrics,
    capabilities: &CgroupCapabilities,
    config: &CgroupConfig,
    requested_mode: SessionMode,
    owner_uid: u32,
) -> Result<SessionPlan> {
    if process.identity.pid <= 1 {
        bail!("PID 0 and PID 1 cannot be attached to a Fenrir game session");
    }
    let root = collector
        .details(process.identity.pid)
        .context("failed to revalidate the initial process")?;
    if root.identity.start_time_ticks != process.identity.start_time_ticks {
        bail!("initial PID was reused while the session plan was being built");
    }
    validate_root_process(&root, owner_uid, config)?;

    let session_id = generate_session_id(&config.session_prefix);
    let fallback_base = capabilities
        .current_cgroup
        .as_deref()
        .or(capabilities.mount_point.as_deref())
        .context("cgroup v2 has no usable mount or current cgroup path")?;
    let base = capabilities
        .writable_base
        .as_deref()
        .unwrap_or(fallback_base);
    let cgroup_path = base.join(&session_id);
    let effective_mode = if requested_mode == SessionMode::ObserveOnly
        || capabilities.writable_base.is_none()
        || !config.enabled
    {
        SessionMode::ObserveOnly
    } else {
        requested_mode
    };

    let mut risks = Vec::new();
    if !capabilities.v2_available {
        risks.push("cgroups v2 are unavailable".to_owned());
    }
    if capabilities.writable_base.is_none() {
        risks.push("no delegated writable base; plan falls back to observation".to_owned());
    }
    if config.controllers.memory && !capabilities.memory_controller_available {
        risks.push("memory controller is unavailable".to_owned());
    }
    if config.controllers.memory && !capabilities.memory_controller_enabled {
        risks.push("memory controller is not enabled for child cgroups".to_owned());
    }
    if !capabilities.can_move_processes {
        risks.push("process movement permission was not detected".to_owned());
    }
    if !config.experimental.allow_process_move {
        risks.push("active process movement is disabled by configuration".to_owned());
    }

    let mut known_processes = Vec::new();
    let details = collector
        .tree_details(process)
        .context("failed to inspect the game process tree")?;
    for detail in details {
        if let Some(reason) = unsafe_process_reason(&detail, owner_uid, config) {
            if detail.identity.pid == process.identity.pid {
                bail!(reason);
            }
            risks.push(format!(
                "PID {} ({}) excluded: {reason}",
                detail.identity.pid, detail.command
            ));
            continue;
        }
        known_processes.push(SessionProcess {
            pid: detail.identity.pid,
            start_time_ticks: detail.identity.start_time_ticks,
            uid: detail.uid,
            command: detail.command,
            original_cgroup: resolve_membership(capabilities, &detail.cgroup)?,
            approved_for_move: detail.identity.pid == process.identity.pid
                || config.attach_descendants,
            moved: false,
            moved_unix_seconds: None,
        });
    }

    let created_unix_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut session = GameSession::new(
        session_id,
        process.identity.pid,
        process.identity.start_time_ticks,
        owner_uid,
        cgroup_path.clone(),
        effective_mode,
        created_unix_seconds,
        known_processes,
    )?;
    session.transition(SessionLifecycle::Prepared)?;

    let mut files_to_read = Vec::new();
    for process in &session.known_processes {
        let process_root = collector.proc_root().join(process.pid.to_string());
        files_to_read.extend([
            process_root.join("stat"),
            process_root.join("status"),
            process_root.join("cgroup"),
        ]);
    }
    files_to_read.extend(capability_files(base));

    let mut actions = Vec::new();
    let mut rollback_actions = Vec::new();
    if effective_mode != SessionMode::ObserveOnly {
        if config.controllers.memory
            && capabilities.memory_controller_available
            && !capabilities.memory_controller_enabled
            && config.experimental.allow_subtree_control_write
        {
            actions.push(PlannedAction::EnableController {
                controller: "memory".to_owned(),
            });
            rollback_actions.push(PlannedAction::WriteValue {
                path: base.join("cgroup.subtree_control"),
                value: "-memory".to_owned(),
            });
        }
        actions.push(PlannedAction::CreateDirectory {
            path: cgroup_path.clone(),
        });
        rollback_actions.insert(
            0,
            PlannedAction::RemoveDirectory {
                path: cgroup_path.clone(),
            },
        );
        for process in session
            .known_processes
            .iter()
            .filter(|process| process.approved_for_move)
        {
            actions.push(PlannedAction::MoveProcess {
                pid: process.pid,
                from: process.original_cgroup.clone(),
                to: cgroup_path.clone(),
            });
            rollback_actions.insert(
                0,
                PlannedAction::MoveProcess {
                    pid: process.pid,
                    from: cgroup_path.clone(),
                    to: process.original_cgroup.clone(),
                },
            );
        }
    }

    Ok(SessionPlan {
        session,
        identity_validated: true,
        files_to_read,
        actions,
        rollback_actions,
        risks,
    })
}

fn validate_root_process(
    process: &ProcessDetails,
    owner_uid: u32,
    config: &CgroupConfig,
) -> Result<()> {
    if let Some(reason) = unsafe_process_reason(process, owner_uid, config) {
        bail!(reason);
    }
    Ok(())
}

fn unsafe_process_reason(
    process: &ProcessDetails,
    owner_uid: u32,
    config: &CgroupConfig,
) -> Option<String> {
    if process.identity.pid <= 1 {
        Some("PID is reserved or system-critical".to_owned())
    } else if process.uid != owner_uid {
        Some(format!(
            "process UID {} differs from Fenrir UID {owner_uid}",
            process.uid
        ))
    } else if process.kernel_thread {
        Some("kernel threads cannot be attached".to_owned())
    } else if config
        .protected_process_names
        .iter()
        .any(|name| name == &process.command)
    {
        Some("process is explicitly protected by configuration".to_owned())
    } else {
        None
    }
}

fn resolve_membership(capabilities: &CgroupCapabilities, membership: &Path) -> Result<PathBuf> {
    let mount_root = capabilities
        .mount_root
        .as_deref()
        .context("cgroup mount root is unavailable")?;
    let mount_point = capabilities
        .mount_point
        .as_deref()
        .context("cgroup mount point is unavailable")?;
    let suffix = membership.strip_prefix(mount_root).with_context(|| {
        format!(
            "process cgroup {} is outside mount root {}",
            membership.display(),
            mount_root.display()
        )
    })?;
    Ok(mount_point.join(suffix))
}

fn capability_files(base: &Path) -> Vec<PathBuf> {
    [
        "cgroup.controllers",
        "cgroup.subtree_control",
        "cgroup.procs",
        "cgroup.events",
        "memory.current",
        "memory.stat",
        "memory.events",
        "memory.events.local",
        "memory.pressure",
        "memory.low",
        "memory.high",
        "memory.max",
    ]
    .into_iter()
    .map(|file| base.join(file))
    .collect()
}
