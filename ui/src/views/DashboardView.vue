<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import TrendChart from '../components/TrendChart.vue'
import EventLog from '../components/EventLog.vue'
import { action, refreshProcesses, state } from '../store'

const selectedPid = ref<number | null>(null)
const preset = ref<'Safe' | 'Balanced' | 'Experimental'>('Safe')
const experimentalConfirmation = ref('')
const query = ref('')
const processes = computed(() => state.processes
  .filter((process) => `${process.pid} ${process.name} ${process.command}`.toLowerCase().includes(query.value.toLowerCase()))
  .sort((left, right) => Number(right.probable_game) - Number(left.probable_game))
  .slice(0, 50))
const expectedConfirmation = computed(() => selectedPid.value ? `INICIAR EXPERIMENTAL ${selectedPid.value}` : '')
const selectedProcess = computed(() => state.processes.find((process) => process.pid === selectedPid.value) ?? null)
const visualActive = computed(() => state.uiVisibility === 'visible')
const canStart = computed(() => Boolean(selectedPid.value && !state.busy && !state.snapshot?.runtime.running && (preset.value !== 'Experimental' || (state.snapshot?.machine_recommendation.allow_experimental !== false && experimentalConfirmation.value === expectedConfirmation.value))))
const memoryUsed = computed(() => state.snapshot ? state.snapshot.memory_total_bytes - state.snapshot.memory_available_bytes : 0)
const memoryPct = computed(() => state.snapshot ? memoryUsed.value / state.snapshot.memory_total_bytes * 100 : 0)
onMounted(() => void refreshProcesses().catch(() => undefined))
const bytes = (value?: number | null) => value == null ? '—' : `${(value / 1_073_741_824).toFixed(2)} GiB`
async function startSession() {
  if (!canStart.value || !selectedPid.value) return
  await action('StartSession', { pid: selectedPid.value, preset: preset.value, confirmation: preset.value === 'Experimental' ? experimentalConfirmation.value : null })
  experimentalConfirmation.value = ''
}
function selectProcess(pid: number) {
  selectedPid.value = pid
  const process = state.processes.find((candidate) => candidate.pid === pid)
  if (process?.detected_profile?.auto_suggest) preset.value = state.snapshot?.machine_recommendation.default_preset === 'Safe' ? 'Safe' : 'Balanced'
}
</script>

<template>
  <div class="dashboard-grid">
    <section class="metrics">
      <article class="metric-card"><p>RAM em uso</p><strong>{{ bytes(memoryUsed) }}</strong><span>{{ memoryPct.toFixed(1) }}% do sistema</span><div class="meter"><i :style="{ width: `${memoryPct}%` }"></i></div></article>
      <article class="metric-card"><p>Swap em uso</p><strong>{{ bytes(state.snapshot?.swap_used_bytes) }}</strong><span>de {{ bytes(state.snapshot?.swap_total_bytes) }}</span></article>
      <article class="metric-card"><p>PSI global / cgroup</p><strong>{{ state.snapshot?.psi_some_avg10?.toFixed(2) ?? '—' }} / {{ state.snapshot?.cgroup_psi_some_avg10?.toFixed(2) ?? '—' }}</strong><span>some avg10 · full {{ state.snapshot?.psi_full_avg10?.toFixed(2) ?? '—' }}</span></article>
      <article class="metric-card"><p>Policy</p><strong class="text-value">{{ state.snapshot?.policy_state ?? 'IDLE' }}</strong><span>{{ state.snapshot?.policy_reasons[0] ?? 'sem pressão corroborada' }}</span></article>
      <article class="metric-card"><p>Jogo / memory.current</p><strong>{{ bytes(state.snapshot?.memory_current_bytes ?? state.snapshot?.process?.tree_rss_bytes) }}</strong><span>{{ state.snapshot?.session_process_count || state.snapshot?.process?.tree_process_count || 0 }} processos</span></article>
      <article class="metric-card"><p>memory.low</p><strong>{{ bytes(state.snapshot?.memory_low_current_bytes) }}</strong><span>original {{ bytes(state.snapshot?.memory_low_original_bytes) }} · sugerido {{ bytes(state.snapshot?.memory_low_suggested_bytes) }}</span></article>
      <article class="metric-card"><p>OOM / OOM kill</p><strong>{{ state.snapshot?.oom_events ?? 0 }} / {{ state.snapshot?.oom_kill_events ?? 0 }}</strong><span>{{ state.snapshot?.major_faults ?? 0 }} major faults</span></article>
      <article class="metric-card"><p>Fenrir</p><strong>{{ state.snapshot?.fenrir_cpu_percent.toFixed(1) ?? '0.0' }}%</strong><span>{{ bytes(state.snapshot?.fenrir_rss_bytes) }} · {{ state.snapshot?.fenrir_open_files ?? 0 }} FDs · fila {{ state.snapshot?.event_queue_len ?? 0 }}</span></article>
      <article class="metric-card"><p>Saúde / fora do cgroup</p><strong class="text-value">{{ state.snapshot?.telemetry_healthy ? 'SAUDÁVEL' : 'DEGRADADA' }}</strong><span>{{ bytes(state.snapshot?.memory_outside_cgroup_bytes) }} fora do cgroup</span></article>
    </section>
    <template v-if="visualActive">
      <section class="panel chart-panel"><div class="panel-head"><div><p class="eyebrow">HISTÓRICO · BOUNDED</p><h2>Memória disponível e swap</h2></div></div><TrendChart :points="state.memoryHistory" :labels="['Disponível', 'Swap']" :colors="['#55d6be', '#e5b567']" bytes /></section>
      <section class="panel chart-panel"><div class="panel-head"><div><p class="eyebrow">PRESSÃO</p><h2>PSI some / full</h2></div></div><TrendChart :points="state.psiHistory" :labels="['Some', 'Full']" :colors="['#75a7ff', '#ff7185']" /></section>
      <section class="panel chart-panel cgroup-chart"><div class="panel-head"><div><p class="eyebrow">SESSÃO</p><h2>Jogo e memory.low</h2></div></div><TrendChart :points="state.cgroupHistory" :labels="['Jogo', 'memory.low']" :colors="['#b28cff', '#e5b567']" bytes /></section>
      <section class="panel chart-panel cgroup-chart"><div class="panel-head"><div><p class="eyebrow">TRANSIÇÕES</p><h2>Estado policy (0–4) e OOM</h2></div></div><TrendChart :points="state.policyHistory" :labels="['Policy', 'OOM']" :colors="['#75a7ff', '#ff7185']" /></section>
    </template>
    <section v-else class="panel visual-paused"><p class="eyebrow">BAIXO CONSUMO</p><h2>Gráficos desmontados</h2><p>O daemon continua coletando; a UI mantém apenas o resumo da bandeja.</p></section>
    <section class="panel process-panel">
      <div class="panel-head"><div><p class="eyebrow">PROCESSOS DO USUÁRIO</p><h2>Escolher o jogo</h2></div><button class="ghost" @click="refreshProcesses">Atualizar</button></div>
      <input v-model="query" aria-label="Buscar processo" placeholder="PID, nome ou comando…" />
      <div class="process-list" role="listbox" aria-label="Processos elegíveis">
        <button v-for="process in processes" :key="process.pid" class="process-row" :class="{ selected: selectedPid === process.pid }" :disabled="!process.eligible" @click="selectProcess(process.pid)">
          <span class="pid">{{ process.pid }}</span><strong>{{ process.name }}</strong><span class="cmd">{{ process.command }}</span><span>{{ bytes(process.rss_bytes) }}</span><span class="eligibility">{{ process.compatibility_layer ?? (process.probable_game ? 'JOGO' : (process.eligible ? 'ELEGÍVEL' : 'BLOQUEADO')) }}</span>
        </button>
      </div>
      <div v-if="selectedProcess?.detected_profile" class="detected-profile" :data-confidence="selectedProcess.detected_profile.confidence"><strong>Perfil detectado: {{ selectedProcess.detected_profile.name }}</strong><span>Origem: {{ selectedProcess.detected_profile.origin }} · Confiança: {{ selectedProcess.detected_profile.confidence }} · Processo principal: {{ selectedProcess.detected_profile.main_process }} · {{ selectedProcess.detected_profile.associated_pids.length }} associados</span><em v-if="!selectedProcess.detected_profile.auto_suggest">Nome isolado é apenas diagnóstico; nenhuma sessão será sugerida automaticamente.</em></div>
      <p v-if="state.snapshot?.machine_recommendation.warning" class="notice">Perfil {{ state.snapshot.machine_recommendation.tier }}: {{ state.snapshot.machine_recommendation.warning }}</p>
      <div class="preset-grid" aria-label="Preset da sessão">
        <button :class="{ selected: preset === 'Safe' }" @click="preset = 'Safe'"><strong>Safe</strong><span>Observa a cada 1 s. Zero escrita.</span></button>
        <button :class="{ selected: preset === 'Balanced' }" @click="preset = 'Balanced'"><strong>Balanced</strong><span>Simula decisões adaptativas. Zero escrita.</span></button>
        <button class="experimental" :class="{ selected: preset === 'Experimental' }" @click="preset = 'Experimental'"><strong>Experimental</strong><span>Active com gates e rollback conservador.</span></button>
      </div>
      <label v-if="preset === 'Experimental'" class="experimental-confirm">Confirmação obrigatória: <code>{{ expectedConfirmation }}</code><input v-model="experimentalConfirmation" autocomplete="off" /></label>
      <div class="action-bar"><span>PID selecionado: <strong>{{ selectedPid ?? 'nenhum' }}</strong> · preset <strong>{{ preset }}</strong></span><span v-if="state.snapshot?.runtime.running" class="runtime-state">EM SESSÃO · {{ state.snapshot.runtime.preset }} · PID {{ state.snapshot.runtime.pid }}</span><button :disabled="!canStart" @click="startSession">Iniciar sessão</button><button class="danger" :disabled="!state.snapshot?.runtime.running || state.busy" @click="action('StopRuntime')">Encerrar e fazer rollback</button></div>
    </section>
    <EventLog v-if="visualActive" :events="state.events" />
  </div>
</template>
