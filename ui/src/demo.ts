import type { Request, Transport } from './ipc'

const now = Date.now()
const events = [
  { unix_millis: now - 8000, level: 'info', kind: 'daemon', message: 'private IPC daemon started' },
  { unix_millis: now - 5200, level: 'info', kind: 'runtime', message: 'observe started for disposable PID 28471' },
  { unix_millis: now - 2100, level: 'warn', kind: 'policy', message: 'Elevated: memory PSI and swap growth corroborated' },
]
const sessions = [{ id: 'qa-steam-28471', initial_pid: 28471, mode: 'dry-run', lifecycle: 'running', updated_unix_seconds: Math.floor(now / 1000), error: null }]

export const demoTransport: Transport = async <T>(request: Request): Promise<T> => {
  const type = request.type
  if (type === 'GetSnapshot') return {
    captured_unix_millis: Date.now(), memory_total_bytes: 34_359_738_368, memory_available_bytes: 12_884_901_888,
    swap_total_bytes: 8_589_934_592, swap_used_bytes: 1_395_864_576, psi_some_avg10: 1.82, psi_full_avg10: 0.17,
    runtime: { running: true, pid: 28471, mode: 'Observe', preset: 'Safe', session_id: null, started_unix_seconds: Math.floor(now / 1000) - 82, last_error: null },
    active_opt_ins: { cgroup_enabled: true, cgroup_mode_active: false, runtime_active_enabled: false, allow_active_run: false, allow_process_move: false, memory_low_enabled: false, memory_low_active: false },
    policy_state: 'Elevated', policy_reasons: ['PSI some acima do limiar configurado'],
    process: { pid: 28471, name: 'game-qa', rss_bytes: 4_200_000_000, tree_rss_bytes: 5_321_000_000, tree_process_count: 7 },
    cgroup_psi_some_avg10: 2.1, cgroup_psi_full_avg10: 0.2, memory_current_bytes: 5_321_000_000,
    memory_low_original_bytes: 0, memory_low_current_bytes: 0, memory_low_suggested_bytes: 2_147_483_648,
    memory_outside_cgroup_bytes: 16_153_836_480, session_process_count: 7, oom_events: 0, oom_kill_events: 0,
    major_faults: 28, fenrir_cpu_percent: 0.4, fenrir_rss_bytes: 18_874_368, fenrir_open_files: 11,
    event_queue_len: 3, telemetry_healthy: true, events,
    machine_recommendation: { tier: '8 GiB+', default_preset: 'Balanced', allow_experimental: true, experimental_maximum_low_mb: 512, visual_history_limit: 300, recommend_hidden_ui: false, warning: null, logical_cpus: 4, cpu_warning: null }, snapshot_scan_duration_ms: 2,
  } as T
  if (type === 'ListProcesses') return [
    { pid: 28471, name: 'game-qa', command: 'flatpak run org.vinegarhq.Sober', rss_bytes: 4_200_000_000, cgroup: '/user.slice/app-flatpak-org.vinegarhq.Sober-42.scope', eligible: true, refusal_reason: null, probable_game: true, compatibility_layer: null, detected_profile: { id: 'sober-roblox', name: 'Sober / Roblox', version: 1, origin: 'Flatpak', confidence: 'high', auto_suggest: true, main_pid: 28471, main_process: 'game-qa', associated_pids: [28471, 29102] } },
    { pid: 29102, name: 'render-worker', command: 'render-worker --type=gpu', rss_bytes: 1_280_000_000, cgroup: '/user.slice/qa.scope', eligible: true, refusal_reason: null, probable_game: false, compatibility_layer: null },
    { pid: 1, name: 'systemd', command: '/sbin/init', rss_bytes: 20_000_000, cgroup: '/', eligible: false, refusal_reason: 'PID 0/1 is never eligible', probable_game: false, compatibility_layer: null },
  ] as T
  if (type === 'ListSessions') return sessions as T
  if (type === 'ListSessionReports') return ['report-game-28471'] as T
  if (type === 'InspectSessionReport') return { format: 'FENRIR_SESSION_REPORT_V1', id: 'report-game-28471', session_id: 'qa-steam-28471', started_at: Math.floor(now / 1000) - 682, ended_at: Math.floor(now / 1000) - 82, duration_seconds: 600, process_name: 'game-qa', mode: 'DryRun', peak_game_memory_bytes: 5_900_000_000, minimum_available_memory_bytes: 10_200_000_000, peak_swap_bytes: 1_500_000_000, peak_global_psi: 2.4, peak_cgroup_psi: 2.8, oom_events: 0, oom_kill_events: 0, memory_low_changes: [], policy_transitions: [{ unix_seconds: Math.floor(now / 1000) - 500, from: 'Normal', to: 'Elevated', reasons: ['PSI corroborada'] }], rollback_result: { status: 'complete', errors: [], memory_low_restored: true }, runtime_overhead: { average_cpu_percent: 0.3, peak_cpu_percent: 1.2, peak_rss_bytes: 20_000_000, initial_rss_bytes: 18_000_000, final_rss_bytes: 19_000_000, initial_open_files: 9, final_open_files: 9, peak_open_files: 12, peak_event_queue_len: 4, samples: 600 } } as T
  if (type === 'ExportSessionReport') return { path: '/run/user/1000/fenrir/reports/report-game-28471.json', bytes: 2400 } as T
  if (type === 'InspectSession') return { session: { id: 'qa-steam-28471', initial_pid: 28471, mode: 'dry-run', lifecycle: 'running', cgroup_path: '/sys/fs/cgroup/user.slice/fenrir/qa-steam-28471', rollback_status: 'not-started', rollback_errors: [], known_processes: [{ pid: 28471, command: 'game-qa', approved_for_move: true, moved: false }, { pid: 29102, command: 'render-worker', approved_for_move: true, moved: false }], memory_protection: { original_low_bytes: 0, applied_low_bytes: null, pending_target_bytes: null, restore_status: 'not-required', errors: [] } }, memory_low_current_bytes: 0 } as T
  if (type === 'GetMemoryPlan') return { session_id: 'qa-steam-28471', current_low_bytes: 0, original_low_bytes: 0, suggested_low_bytes: 2_147_483_648, maximum_allowed_bytes: 4_294_967_296, game_current_bytes: 5_321_000_000, system_reserve_bytes: 2_147_483_648, desktop_reserve_bytes: 1_073_741_824, safety_margin_bytes: 536_870_912, applicable: true, reason: 'Pressão crítica corroborada; aumento limitado pelo orçamento e pelo passo configurado.', warnings: [], recommendation: 'IncreaseLow' } as T
  if (type === 'RunDoctor') return { profile: { compatibility: 'DryRunOnly', kernel_release: '6.12.28-qa', distribution: 'Fedora Linux 42', systemd_version: 'systemd 257', memory_controller: 'Available', delegation: 'PermissionDenied', psi_global: 'Available', psi_cgroup: 'Available', cgroup_namespace: false, lsm: ['selinux'], reasons: ['cgroup v2 detected', 'memory controller available', 'process movement remains fail-closed'] }, checks: [{ name: 'cgroup-v2', status: 'pass', detail: 'unified hierarchy detected' }, { name: 'memory-controller', status: 'pass', detail: 'memory.current and memory.events readable' }, { name: 'delegation', status: 'permission-required', detail: 'active mode requires explicit delegated subtree' }, { name: 'ipc-socket', status: 'pass', detail: 'owner-only Unix socket; framed/versioned/bounded messages' }, { name: 'journal', status: 'pass', detail: 'private journal available; 1 session' }] } as T
  if (type === 'ExportDiagnostic') return { path: '/run/user/1000/fenrir/diagnostics/diagnostic-demo.json', bytes: 1842 } as T
  return {} as T
}
