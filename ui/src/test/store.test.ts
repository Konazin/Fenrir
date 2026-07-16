import { beforeEach, describe, expect, it, vi } from 'vitest'
import { setTransport } from '../ipc'
import { appendBounded, notificationAllowed, pollDelayMs, pollOnce, refreshProcesses, setUiVisibility, state } from '../store'
import type { Snapshot } from '../types'

const snapshot: Snapshot = {
  captured_unix_millis: 1000,
  memory_total_bytes: 16_000,
  memory_available_bytes: 4_000,
  swap_total_bytes: 8_000,
  swap_used_bytes: 2_000,
  psi_some_avg10: 1.2,
  psi_full_avg10: 0.2,
  runtime: { running: false, pid: null, mode: null, preset: null, session_id: null, started_unix_seconds: null, last_error: null },
  active_opt_ins: { cgroup_enabled: true, cgroup_mode_active: false, runtime_active_enabled: false, allow_active_run: false, allow_process_move: false, memory_low_enabled: false, memory_low_active: false },
  policy_state: 'Critical', policy_reasons: ['critical pressure'],
  process: null,
  cgroup_psi_some_avg10: null, cgroup_psi_full_avg10: null, memory_current_bytes: null,
  memory_low_original_bytes: null, memory_low_current_bytes: null, memory_low_suggested_bytes: null,
  memory_outside_cgroup_bytes: null, session_process_count: 0, oom_events: 0, oom_kill_events: 0,
  major_faults: null, fenrir_cpu_percent: 0, fenrir_rss_bytes: 10, fenrir_open_files: 8,
  event_queue_len: 1, telemetry_healthy: false,
  events: [{ unix_millis: 1000, level: 'warn', kind: 'policy', message: 'critical pressure' }],
  machine_recommendation: { tier: '8 GiB+', default_preset: 'Balanced', allow_experimental: true, experimental_maximum_low_mb: 512, visual_history_limit: 300, recommend_hidden_ui: false, warning: null, logical_cpus: 4, cpu_warning: null },
  snapshot_scan_duration_ms: 2,
}

describe('bounded polling store', () => {
  beforeEach(() => {
    state.connected = false; state.stale = true; state.uiVisibility = 'visible'; state.memoryHistory.splice(0); state.psiHistory.splice(0); state.events.splice(0)
  })

  it('renders a valid snapshot and critical event without calculating policy', async () => {
    setTransport(vi.fn().mockResolvedValue(snapshot))
    await pollOnce()
    expect(state.connected).toBe(true)
    expect(state.snapshot?.memory_available_bytes).toBe(4000)
    expect(state.events[0].message).toContain('critical')
  })

  it('surfaces Emergency exactly as classified by the daemon', async () => {
    setTransport(vi.fn().mockResolvedValue({ ...snapshot, policy_state: 'Emergency', policy_reasons: ['new OOM kill'] }))
    await pollOnce()
    expect(state.snapshot?.policy_state).toBe('Emergency')
    expect(state.snapshot?.policy_reasons).toEqual(['new OOM kill'])
  })

  it('keeps stale data and reports disconnected state', async () => {
    state.snapshot = snapshot
    setTransport(vi.fn().mockRejectedValue(new Error('socket unavailable')))
    await pollOnce()
    expect(state.connected).toBe(false)
    expect(state.stale).toBe(true)
    expect(state.snapshot).toEqual(snapshot)
  })

  it('coalesces concurrent polls', async () => {
    let resolve!: (value: Snapshot) => void
    const transport = vi.fn(() => new Promise<Snapshot>((done) => { resolve = done }))
    setTransport(transport as unknown as import('../ipc').Transport)
    const first = pollOnce(); const second = pollOnce(); resolve(snapshot)
    await Promise.all([first, second])
    expect(transport).toHaveBeenCalledTimes(1)
  })

  it('bounds history under overflow', () => {
    const values: number[] = []
    for (let index = 0; index < 500; index++) appendBounded(values, index)
    expect(values).toHaveLength(300)
    expect(values[0]).toBe(200)
  })

  it('bounds event overflow from the daemon response', async () => {
    const events = Array.from({ length: 260 }, (_, index) => ({ unix_millis: index, level: 'info', kind: 'sample', message: String(index) }))
    setTransport(vi.fn().mockResolvedValue({ ...snapshot, events }))
    await pollOnce()
    expect(state.events).toHaveLength(200)
    expect(state.events[0].message).toBe('60')
  })

  it('preserves backend refusal for unsafe processes', async () => {
    setTransport(vi.fn().mockResolvedValue([{ pid: 1, name: 'init', command: 'init', rss_bytes: 1, cgroup: '/', eligible: false, refusal_reason: 'PID 0/1 is never eligible' }]))
    await refreshProcesses()
    expect(state.processes[0].eligible).toBe(false)
    expect(state.processes[0].refusal_reason).toContain('never eligible')
  })

  it('clears visual history and does not rebuild it while hidden', async () => {
    state.memoryHistory.push([1, 2, 3])
    setUiVisibility('hidden')
    expect(state.memoryHistory).toHaveLength(0)
    setTransport(vi.fn().mockResolvedValue(snapshot))
    await pollOnce()
    expect(state.memoryHistory).toHaveLength(0)
    expect(state.events).toHaveLength(0)
  })

  it('uses 1s/5s/10s polling and caps urgent hidden mode at 2s', () => {
    expect(pollDelayMs('visible', 'Normal')).toBe(1000)
    expect(pollDelayMs('minimized', 'Normal')).toBe(5000)
    expect(pollDelayMs('hidden', 'Normal')).toBe(10000)
    expect(pollDelayMs('hidden', 'Critical')).toBe(2000)
  })

  it('rate limits Critical/Emergency notifications for five minutes', () => {
    expect(notificationAllowed('Critical', true, 'granted', 0, 300_000)).toBe(true)
    expect(notificationAllowed('Emergency', true, 'granted', 1000, 2000)).toBe(false)
    expect(notificationAllowed('Normal', true, 'granted', 0, 900_000)).toBe(false)
  })
})
