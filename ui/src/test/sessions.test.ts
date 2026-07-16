import { mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import SessionsView from '../views/SessionsView.vue'
import { setTransport } from '../ipc'
import { state } from '../store'

const detail = {
  session: { id: 'qa-123', initial_pid: 321, mode: 'dry-run', lifecycle: 'running', cgroup_path: '/sys/fs/cgroup/qa-123', rollback_status: 'not-started', rollback_errors: [], known_processes: [{ pid: 321, command: 'qa-game', approved_for_move: true, moved: false }], memory_protection: { original_low_bytes: 0, applied_low_bytes: null, pending_target_bytes: null, restore_status: 'not-required', errors: [] } },
  memory_low_current_bytes: 0,
}

describe('memory.low confirmation', () => {
  beforeEach(() => { state.session = detail; state.memoryPlan = { session_id: 'qa-123', current_low_bytes: 0, original_low_bytes: 0, suggested_low_bytes: 268435456, maximum_allowed_bytes: 536870912, game_current_bytes: 200000000, system_reserve_bytes: 100, desktop_reserve_bytes: 100, safety_margin_bytes: 100, applicable: true, reason: 'bounded backend plan', warnings: [], recommendation: 'IncreaseLow' }; state.sessions = []; state.reportIds = []; state.report = null; state.connected = true; state.snapshot = { runtime: { running: true, preset: 'Experimental', session_id: 'qa-123', pid: 321 }, active_opt_ins: { cgroup_enabled: true, cgroup_mode_active: true, runtime_active_enabled: true, allow_active_run: true, allow_process_move: true, memory_low_enabled: true, memory_low_active: true }, telemetry_healthy: true } as never })

  it('requires the exact session phrase before apply', async () => {
    setTransport(vi.fn().mockResolvedValue([]))
    const wrapper = mount(SessionsView)
    const apply = wrapper.get('button.danger')
    expect(apply.attributes('disabled')).toBeDefined()
    await wrapper.get('.confirmation input').setValue('APLICAR errado')
    expect(apply.attributes('disabled')).toBeDefined()
    await wrapper.get('.confirmation input').setValue('APLICAR qa-123')
    expect(apply.attributes('disabled')).toBeUndefined()
  })

  it('offers restore separately from apply', () => {
    setTransport(vi.fn().mockResolvedValue([]))
    const wrapper = mount(SessionsView)
    expect(wrapper.text()).toContain('Restaurar original')
    expect(wrapper.text()).toContain('Nenhum memory.max')
  })

  it('keeps an applicable plan blocked when active opt-ins are absent', async () => {
    if (state.snapshot) state.snapshot.active_opt_ins.memory_low_active = false
    const wrapper = mount(SessionsView)
    await wrapper.get('.confirmation input').setValue('APLICAR qa-123')
    expect(wrapper.get('button.danger').attributes('disabled')).toBeDefined()
    expect(wrapper.text()).toContain('Aplicação bloqueada')
  })
})
