import { mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import DashboardView from '../views/DashboardView.vue'
import { setTransport } from '../ipc'
import type { Transport } from '../ipc'
import { state } from '../store'

describe('process selection', () => {
  beforeEach(() => {
    state.snapshot = null
    state.uiVisibility = 'visible'
    state.paused = true
  })
  afterEach(() => { state.paused = false })

  it('selects only the eligible disposable process', async () => {
    const processes = [
      { pid: 4242, name: 'qa-sleep', command: 'sleep 120', rss_bytes: 1000, cgroup: '/user.slice', eligible: true, refusal_reason: null },
      { pid: 1, name: 'init', command: 'init', rss_bytes: 1000, cgroup: '/', eligible: false, refusal_reason: 'blocked' },
    ]
    state.processes = processes
    setTransport(vi.fn().mockResolvedValue(processes))
    const wrapper = mount(DashboardView, { global: { stubs: { TrendChart: true, EventLog: true } } })
    await wrapper.findAll('.process-row')[0].trigger('click')
    expect(wrapper.text()).toContain('PID selecionado: 4242')
    expect(wrapper.findAll('.process-row')[1].attributes('disabled')).toBeDefined()
  })

  it('starts Safe through the preset session request', async () => {
    const processes = [{ pid: 4242, name: 'qa-game', command: 'game', rss_bytes: 1000, cgroup: '/user.slice', eligible: true, refusal_reason: null, probable_game: true, compatibility_layer: null }]
    state.processes = processes
    const transport = vi.fn(async (request) => request.type === 'ListProcesses' ? processes : state.snapshot)
    setTransport(transport as unknown as Transport)
    const wrapper = mount(DashboardView, { global: { stubs: { TrendChart: true, EventLog: true } } })
    await wrapper.find('.process-row').trigger('click')
    await wrapper.get('.action-bar button:not(.danger)').trigger('click')
    expect(transport).toHaveBeenCalledWith(expect.objectContaining({ type: 'StartSession', pid: 4242, preset: 'Safe' }))
  })

  it('requires the PID-bound phrase for Experimental', async () => {
    const processes = [{ pid: 4242, name: 'qa-game', command: 'wine game.exe', rss_bytes: 1000, cgroup: '/user.slice', eligible: true, refusal_reason: null, probable_game: true, compatibility_layer: 'Wine' }]
    state.processes = processes
    setTransport(vi.fn(async (request) => request.type === 'ListProcesses' ? processes : state.snapshot) as unknown as Transport)
    const wrapper = mount(DashboardView, { global: { stubs: { TrendChart: true, EventLog: true } } })
    await wrapper.find('.process-row').trigger('click')
    await wrapper.findAll('.preset-grid button')[2].trigger('click')
    const start = wrapper.get('.action-bar button:not(.danger)')
    expect(start.attributes('disabled')).toBeDefined()
    await wrapper.get('.experimental-confirm input').setValue('INICIAR EXPERIMENTAL errado')
    expect(start.attributes('disabled')).toBeDefined()
    await wrapper.get('.experimental-confirm input').setValue('INICIAR EXPERIMENTAL 4242')
    expect(start.attributes('disabled')).toBeUndefined()
  })

  it('keeps Experimental disabled for the backend 2 GiB recommendation', async () => {
    const processes = [{ pid: 4242, name: 'sober', command: 'sober', rss_bytes: 1000, cgroup: '/user.slice/app-flatpak-org.vinegarhq.Sober.scope', eligible: true, refusal_reason: null, probable_game: true, compatibility_layer: null }]
    state.processes = processes
    state.snapshot = {
      memory_total_bytes: 2_147_483_648,
      memory_available_bytes: 1_073_741_824,
      swap_total_bytes: 0,
      swap_used_bytes: 0,
      psi_some_avg10: 0,
      psi_full_avg10: 0,
      runtime: { running: false },
      policy_state: 'Normal',
      policy_reasons: [],
      fenrir_cpu_percent: 0,
      machine_recommendation: { allow_experimental: false, tier: '2 GiB', default_preset: 'Safe' },
    } as never
    setTransport(vi.fn(async (request) => request.type === 'ListProcesses' ? processes : state.snapshot) as unknown as Transport)
    const wrapper = mount(DashboardView, { global: { stubs: { TrendChart: true, EventLog: true } } })
    await wrapper.find('.process-row').trigger('click')
    await wrapper.findAll('.preset-grid button')[2].trigger('click')
    await wrapper.get('.experimental-confirm input').setValue('INICIAR EXPERIMENTAL 4242')
    expect(wrapper.get('.action-bar button:not(.danger)').attributes('disabled')).toBeDefined()
  })

  it('unmounts every graph while the UI is hidden', () => {
    state.uiVisibility = 'hidden'
    setTransport(vi.fn().mockResolvedValue([]))
    const wrapper = mount(DashboardView, { global: { stubs: { TrendChart: true, EventLog: true } } })
    expect(wrapper.findAllComponents({ name: 'TrendChart' })).toHaveLength(0)
    expect(wrapper.text()).toContain('Gráficos desmontados')
  })
})
