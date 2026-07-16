export type RuntimeStatus = {
  running: boolean
  pid: number | null
  mode: string | null
  preset: string | null
  session_id: string | null
  started_unix_seconds: number | null
  last_error: string | null
}

export type EventItem = { unix_millis: number; level: string; kind: string; message: string }

export type Snapshot = {
  captured_unix_millis: number
  memory_total_bytes: number
  memory_available_bytes: number
  swap_total_bytes: number
  swap_used_bytes: number
  psi_some_avg10: number | null
  psi_full_avg10: number | null
  runtime: RuntimeStatus
  active_opt_ins: { cgroup_enabled: boolean; cgroup_mode_active: boolean; runtime_active_enabled: boolean; allow_active_run: boolean; allow_process_move: boolean; memory_low_enabled: boolean; memory_low_active: boolean }
  policy_state: string | null
  policy_reasons: string[]
  process: null | { pid: number; name: string; rss_bytes: number; tree_rss_bytes: number; tree_process_count: number }
  cgroup_psi_some_avg10: number | null; cgroup_psi_full_avg10: number | null
  memory_current_bytes: number | null; memory_low_original_bytes: number | null
  memory_low_current_bytes: number | null; memory_low_suggested_bytes: number | null
  memory_outside_cgroup_bytes: number | null; session_process_count: number
  oom_events: number; oom_kill_events: number; major_faults: number | null
  fenrir_cpu_percent: number; fenrir_rss_bytes: number; fenrir_open_files: number
  event_queue_len: number; telemetry_healthy: boolean
  events: EventItem[]
  machine_recommendation: {
    tier: string; default_preset: string; allow_experimental: boolean
    experimental_maximum_low_mb: number; visual_history_limit: number
    recommend_hidden_ui: boolean; warning: string | null; logical_cpus: number; cpu_warning: string | null
  }
  snapshot_scan_duration_ms: number
}

export type ProcessItem = {
  pid: number; name: string; command: string; rss_bytes: number; cgroup: string
  eligible: boolean; refusal_reason: string | null; probable_game?: boolean
  compatibility_layer?: string | null
  detected_profile?: {
    id: string; name: string; version: number; origin: string; confidence: 'high' | 'medium' | 'low'
    auto_suggest: boolean; main_pid: number; main_process: string; associated_pids: number[]
  } | null
}

export type SessionItem = {
  id: string; initial_pid: number | null; mode: string | null; lifecycle: string | null
  updated_unix_seconds: number | null; error: string | null
}

export type SessionDetail = {
  session: {
    id: string; initial_pid: number; mode: string; lifecycle: string; cgroup_path: string
    rollback_status: string; rollback_errors: string[]
    known_processes: { pid: number; command: string; approved_for_move: boolean; moved: boolean }[]
    memory_protection: {
      original_low_bytes: number | null; applied_low_bytes: number | null
      pending_target_bytes: number | null; restore_status: string; errors: string[]
    }
  }
  memory_low_current_bytes: number | null
}

export type MemoryPlan = {
  session_id: string; current_low_bytes: number; original_low_bytes: number
  suggested_low_bytes: number; maximum_allowed_bytes: number; game_current_bytes: number
  system_reserve_bytes: number; desktop_reserve_bytes: number; safety_margin_bytes: number
  applicable: boolean; reason: string; warnings: string[]; recommendation: string
}

export type Doctor = {
  profile: { compatibility: string; kernel_release: string; distribution: string | null; reasons: string[]; memory_controller: string; delegation: string; psi_global: string; psi_cgroup: string; cgroup_namespace: boolean; systemd_version: string | null; lsm: string[] }
  checks: { name: string; status: string; detail: string }[]
}

export type SessionReport = {
  format: string; id: string; session_id: string | null; started_at: number; ended_at: number
  duration_seconds: number; process_name: string; mode: string
  profile_id: string | null
  peak_game_memory_bytes: number; minimum_available_memory_bytes: number; peak_swap_bytes: number
  peak_global_psi: number | null; peak_cgroup_psi: number | null; oom_events: number; oom_kill_events: number
  memory_low_changes: { unix_seconds: number; previous_bytes: number; target_bytes: number; verified_bytes: number; action: string }[]
  policy_transitions: { unix_seconds: number; from: string; to: string; reasons: string[] }[]
  rollback_result: { status: string; errors: string[]; memory_low_restored: boolean }
  runtime_overhead: {
    average_cpu_percent: number; peak_cpu_percent: number; peak_rss_bytes: number
    initial_rss_bytes: number; final_rss_bytes: number; initial_open_files: number
    final_open_files: number; peak_open_files: number; peak_event_queue_len: number; samples: number
  }
}
