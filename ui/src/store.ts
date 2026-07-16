import { computed, reactive } from 'vue'
import { request } from './ipc'
import { updateTraySummary, type UiVisibility } from './desktop'
import type { Doctor, EventItem, MemoryPlan, ProcessItem, SessionDetail, SessionItem, SessionReport, Snapshot } from './types'

const MAX_HISTORY_LIMIT = 300

export const state = reactive({
  connected: false,
  stale: true,
  busy: false,
  paused: false,
  uiVisibility: 'visible' as UiVisibility,
  trayAvailable: false,
  closeBehavior: 'minimize-to-tray' as 'minimize-to-tray' | 'exit-interface' | 'ask-always',
  pollCount: 0,
  lastPollIntervalMs: 0,
  lastError: '' as string,
  lastSuccess: 0,
  snapshot: null as Snapshot | null,
  processes: [] as ProcessItem[],
  sessions: [] as SessionItem[],
  reportIds: [] as string[],
  report: null as SessionReport | null,
  reportExportPath: '',
  session: null as SessionDetail | null,
  memoryPlan: null as MemoryPlan | null,
  doctor: null as Doctor | null,
  exportPath: '',
  events: [] as EventItem[],
  memoryHistory: [] as [number, number, number][],
  psiHistory: [] as [number, number, number][],
  cgroupHistory: [] as [number, number, number][],
  policyHistory: [] as [number, number, number][],
})

let polling = false
let stopped = true
let failures = 0
let timer: number | undefined
let lastPollAt = 0
let notificationAt = 0

export const runtime = computed(() => state.snapshot?.runtime)

export async function pollOnce() {
  if (polling || state.paused) return
  polling = true
  try {
    const snapshot = await request<Snapshot>({ type: 'GetSnapshot' })
    state.snapshot = snapshot
    state.connected = true
    state.stale = false
    state.lastError = ''
    state.lastSuccess = Date.now()
    state.lastPollIntervalMs = lastPollAt ? state.lastSuccess - lastPollAt : 0
    lastPollAt = state.lastSuccess
    state.pollCount++
    failures = 0
    if (state.uiVisibility === 'visible') {
      const limit = Math.min(MAX_HISTORY_LIMIT, snapshot.machine_recommendation?.visual_history_limit ?? MAX_HISTORY_LIMIT)
      const time = Number(snapshot.captured_unix_millis)
      appendBounded(state.memoryHistory, [time, snapshot.memory_available_bytes, snapshot.swap_used_bytes], limit)
      appendBounded(state.psiHistory, [time, snapshot.psi_some_avg10 ?? 0, snapshot.psi_full_avg10 ?? 0], limit)
      appendBounded(state.cgroupHistory, [time, snapshot.memory_current_bytes ?? snapshot.process?.tree_rss_bytes ?? 0, snapshot.memory_low_current_bytes ?? 0], limit)
      const policyLevel = ({ Normal: 0, Recovering: 1, Elevated: 2, Critical: 3, Emergency: 4 } as Record<string, number>)[snapshot.policy_state ?? ''] ?? 0
      appendBounded(state.policyHistory, [time, policyLevel, snapshot.oom_events + snapshot.oom_kill_events], limit)
      state.events = snapshot.events.slice(-200)
    }
    void updateTraySummary({
      policy: snapshot.policy_state,
      session: snapshot.process?.name ?? null,
      session_id: snapshot.runtime.session_id,
      mode: snapshot.runtime.preset,
      active: snapshot.runtime.running,
    }).catch(() => undefined)
    maybeNotify(snapshot.policy_state)
  } catch (error) {
    failures++
    state.connected = false
    state.stale = true
    state.lastError = error instanceof Error ? error.message : String(error)
  } finally {
    polling = false
  }
}

export function startPolling() {
  stopped = false
  const schedule = async () => {
    if (stopped) return
    await pollOnce()
    const delay = pollDelayMs(state.uiVisibility, state.snapshot?.policy_state ?? null, failures)
    timer = window.setTimeout(schedule, delay)
  }
  void schedule()
}

export function stopPolling() { stopped = true; if (timer) window.clearTimeout(timer) }

export function setUiVisibility(visibility: UiVisibility) {
  state.uiVisibility = visibility
  if (visibility !== 'visible') {
    state.memoryHistory.splice(0)
    state.psiHistory.splice(0)
    state.cgroupHistory.splice(0)
    state.policyHistory.splice(0)
    state.events.splice(0)
  }
  if (!stopped) {
    if (timer) window.clearTimeout(timer)
    timer = window.setTimeout(() => { stopPolling(); startPolling() }, 0)
  }
}

export async function refreshProcesses() {
  state.processes = await request<ProcessItem[]>({ type: 'ListProcesses' })
}

export async function refreshSessions() {
  state.sessions = await request<SessionItem[]>({ type: 'ListSessions' })
}

export async function refreshReports() {
  state.reportIds = await request<string[]>({ type: 'ListSessionReports' })
}

export async function inspectReport(reportId: string) {
  state.report = await request<SessionReport>({ type: 'InspectSessionReport', report_id: reportId })
}

export async function exportReport(reportId: string) {
  const result = await request<{ path: string }>({ type: 'ExportSessionReport', report_id: reportId })
  state.reportExportPath = result.path
}

export async function inspectSession(sessionId: string) {
  state.session = await request<SessionDetail>({ type: 'InspectSession', session_id: sessionId })
  state.memoryPlan = null
}

export async function getMemoryPlan(sessionId: string) {
  state.memoryPlan = await request<MemoryPlan>({ type: 'GetMemoryPlan', session_id: sessionId })
}

export async function runDoctor() { state.doctor = await request<Doctor>({ type: 'RunDoctor' }) }
export async function exportDiagnostic() {
  const result = await request<{ path: string }>({ type: 'ExportDiagnostic' })
  state.exportPath = result.path
}

export async function action(type: string, payload: Record<string, unknown> = {}) {
  if (state.busy) return
  state.busy = true
  try {
    await request({ type, ...payload })
    await pollOnce()
  } finally { state.busy = false }
}

export function appendBounded<T>(values: T[], value: T, limit = MAX_HISTORY_LIMIT) {
  const current = values.at(-1)
  if (Array.isArray(current) && Array.isArray(value) && current[0] === value[0]) {
    values[values.length - 1] = value
    return
  }
  while (values.length >= limit) values.shift()
  values.push(value)
}

function maybeNotify(policy: string | null) {
  const now = Date.now()
  if (!notificationAllowed(policy, localStorage.getItem('fenrir-alert-notifications') === 'true', typeof Notification === 'undefined' ? 'unsupported' : Notification.permission, notificationAt, now)) return
  notificationAt = now
  new Notification(`Fenrir: ${policy}`, { body: 'Pressão de memória corroborada. Abra a interface para revisar a sessão.' })
}

export function pollDelayMs(visibility: UiVisibility, policy: string | null, failureCount = 0) {
  const urgent = ['Critical', 'Emergency'].includes(policy ?? '')
  const base = urgent ? 2000 : visibility === 'hidden' ? 10000 : visibility === 'minimized' ? 5000 : 1000
  return Math.min(10000, base * 2 ** Math.min(failureCount, 3))
}

export function notificationAllowed(policy: string | null, enabled: boolean, permission: string, last: number, now: number) {
  return ['Critical', 'Emergency'].includes(policy ?? '') && enabled && permission === 'granted' && now - last >= 300_000
}
