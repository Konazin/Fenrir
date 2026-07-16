<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { action, exportReport, getMemoryPlan, inspectReport, inspectSession, refreshReports, refreshSessions, state } from '../store'

const confirmation = ref('')
const filter = ref('')
const sessions = computed(() => state.sessions.filter((session) => `${session.id} ${session.initial_pid}`.includes(filter.value)))
const confirmed = computed(() => state.session && confirmation.value === `APLICAR ${state.session.session.id}`)
const activeGates = computed(() => {
  const gates = state.snapshot?.active_opt_ins
  return Boolean(gates && gates.cgroup_enabled && gates.cgroup_mode_active && gates.runtime_active_enabled && gates.allow_active_run && gates.allow_process_move && gates.memory_low_enabled && gates.memory_low_active)
})
const managedExperimental = computed(() => Boolean(state.snapshot?.runtime.running && state.snapshot.runtime.preset === 'Experimental' && state.snapshot.runtime.session_id === state.session?.session.id))
const canApply = computed(() => Boolean(confirmed.value && state.memoryPlan?.applicable && activeGates.value && managedExperimental.value && state.snapshot?.telemetry_healthy && state.session?.session.lifecycle.toLowerCase() === 'running' && state.connected))
const bytes = (value?: number | null) => value == null ? '—' : `${(value / 1_048_576).toFixed(0)} MiB`
onMounted(() => { void refreshSessions().catch(() => undefined); void refreshReports().catch(() => undefined) })

async function applyLow() { if (!confirmed.value || !state.session) return; await action('ApplyMemoryLow', { session_id: state.session.session.id }); confirmation.value = ''; await inspectSession(state.session.session.id) }
async function restoreLow() { if (!state.session) return; await action('RestoreMemoryLow', { session_id: state.session.session.id }); await inspectSession(state.session.session.id) }
</script>

<template>
  <div class="sessions-grid">
    <aside class="panel session-list-panel"><div class="panel-head"><div><p class="eyebrow">JOURNAL</p><h2>Sessões</h2></div><button class="ghost" @click="refreshSessions">↻</button></div><input v-model="filter" placeholder="Filtrar sessão…" />
      <button v-for="item in sessions" :key="item.id" class="session-row" :class="{ selected: state.session?.session.id === item.id }" @click="inspectSession(item.id)"><strong>{{ item.id }}</strong><span>PID {{ item.initial_pid ?? '—' }} · {{ item.mode ?? 'corrompida' }}</span><span class="lifecycle">{{ item.lifecycle ?? item.error }}</span></button>
      <p v-if="!sessions.length" class="empty">Nenhuma sessão persistida.</p>
      <div class="report-list"><p class="eyebrow">RELATÓRIOS SANITIZADOS</p><button v-for="id in state.reportIds" :key="id" class="session-row" :class="{ selected: state.report?.id === id }" @click="inspectReport(id)"><strong>{{ id }}</strong><span>JSON privado e exportável</span></button><p v-if="!state.reportIds.length" class="empty">Nenhum relatório finalizado.</p></div>
    </aside>
    <div class="session-detail">
      <section class="panel live-session" :data-state="state.stale ? 'stale' : (state.snapshot?.runtime.running ? 'running' : 'idle')">
        <div class="panel-head"><div><p class="eyebrow">TEMPO REAL · INDEPENDENTE DA TELA</p><h2>{{ state.snapshot?.runtime.running ? `Sessão ${state.snapshot.runtime.preset}` : 'Nenhuma sessão ativa' }}</h2></div><span class="badge">{{ state.stale ? 'RECONECTANDO' : (state.snapshot?.telemetry_healthy ? 'SAUDÁVEL' : 'DEGRADADA') }}</span></div>
        <div class="live-values"><span>PID<strong>{{ state.snapshot?.runtime.pid ?? '—' }}</strong></span><span>Policy<strong>{{ state.snapshot?.policy_state ?? 'IDLE' }}</strong></span><span>Jogo<strong>{{ bytes(state.snapshot?.memory_current_bytes ?? state.snapshot?.process?.tree_rss_bytes) }}</strong></span><span>memory.low<strong>{{ bytes(state.snapshot?.memory_low_current_bytes) }}</strong></span><span>PSI cgroup<strong>{{ state.snapshot?.cgroup_psi_some_avg10?.toFixed(2) ?? '—' }}</strong></span><span>OOM kill<strong>{{ state.snapshot?.oom_kill_events ?? 0 }}</strong></span></div>
        <p v-if="state.snapshot?.runtime.last_error" class="danger-copy">Finalização/rollback com erro: {{ state.snapshot.runtime.last_error }}</p><p v-else class="safety-copy">Ao encerrar, o daemon finaliza o relatório e executa o rollback antes de liberar a sessão.</p>
      </section>
      <section v-if="state.session" class="panel">
        <div class="panel-head"><div><p class="eyebrow">DETALHE DA SESSÃO</p><h2>{{ state.session.session.id }}</h2></div><span class="badge">{{ state.session.session.lifecycle }}</span></div>
        <dl class="detail-grid"><div><dt>PID inicial / identidade</dt><dd>{{ state.session.session.initial_pid }}</dd></div><div><dt>Modo</dt><dd>{{ state.session.session.mode }}</dd></div><div><dt>Rollback</dt><dd>{{ state.session.session.rollback_status }}</dd></div><div><dt>memory.low atual</dt><dd>{{ bytes(state.session.memory_low_current_bytes) }}</dd></div><div class="wide"><dt>Cgroup validado pelo backend</dt><dd>{{ state.session.session.cgroup_path }}</dd></div><div class="wide"><dt>Membership</dt><dd>{{ state.session.session.known_processes?.map(process => `${process.pid}:${process.command}${process.moved ? ' (movido)' : ''}`).join(' · ') || 'nenhum processo anexado' }}</dd></div></dl>
      </section>
      <section v-if="state.session" class="panel memory-panel">
        <div class="panel-head"><div><p class="eyebrow">ÚNICO CONTROLE EXPERIMENTAL</p><h2>Plano memory.low</h2></div><button class="ghost" @click="getMemoryPlan(state.session.session.id)">Calcular no backend</button></div>
        <div v-if="state.memoryPlan" class="plan"><div class="plan-values"><span>Atual<strong>{{ bytes(state.memoryPlan.current_low_bytes) }}</strong></span><span>Sugerido<strong>{{ bytes(state.memoryPlan.suggested_low_bytes) }}</strong></span><span>Máximo<strong>{{ bytes(state.memoryPlan.maximum_allowed_bytes) }}</strong></span><span>Reserva sistema<strong>{{ bytes(state.memoryPlan.system_reserve_bytes) }}</strong></span><span>Reserva desktop<strong>{{ bytes(state.memoryPlan.desktop_reserve_bytes) }}</strong></span><span>Margem segurança<strong>{{ bytes(state.memoryPlan.safety_margin_bytes) }}</strong></span></div><p>{{ state.memoryPlan.reason }}</p><p v-for="warning in state.memoryPlan.warnings" :key="warning" class="notice">{{ warning }}</p><p class="notice">{{ state.memoryPlan.applicable && activeGates ? 'Plano aplicável e opt-ins visíveis ativos.' : 'Aplicação bloqueada; o backend revalidará ambiente, lifecycle, telemetria e opt-ins.' }}</p></div>
        <p v-else class="empty">Peça um plano; a interface não calcula orçamento.</p>
        <p class="danger-copy">Somente numa sessão Experimental: o primeiro teste é manual, nunca automático, e limitado pelo backend a no máximo 256 MiB.</p><div class="confirmation"><label>Para aplicar, digite <code>APLICAR {{ state.session.session.id }}</code><input v-model="confirmation" autocomplete="off" /></label><button class="danger" :disabled="!canApply || state.busy" @click="applyLow">Aplicar até 256 MiB</button><button class="ghost" :disabled="state.busy || !state.connected || !activeGates" @click="restoreLow">Restaurar original</button></div>
        <p class="safety-copy">Nenhum memory.max, memory.high, freeze ou kill é exposto por esta interface.</p>
      </section>
      <section v-else class="panel empty-state"><p class="eyebrow">SESSÕES</p><h2>Selecione uma sessão do journal</h2><p>Inspeção, plano e ações são sempre revalidados pelo daemon.</p></section>
      <section v-if="state.report" class="panel report-detail"><div class="panel-head"><div><p class="eyebrow">GAME SESSION REPORT</p><h2>{{ state.report.process_name }}</h2></div><button class="ghost" @click="exportReport(state.report.id)">Exportar JSON</button></div><div class="live-values"><span>Perfil<strong>{{ state.report.profile_id ?? 'genérico' }}</strong></span><span>Duração<strong>{{ state.report.duration_seconds }} s</strong></span><span>Pico do jogo<strong>{{ bytes(state.report.peak_game_memory_bytes) }}</strong></span><span>RAM disponível mínima<strong>{{ bytes(state.report.minimum_available_memory_bytes) }}</strong></span><span>PSI global / cgroup<strong>{{ state.report.peak_global_psi?.toFixed(2) ?? '—' }} / {{ state.report.peak_cgroup_psi?.toFixed(2) ?? '—' }}</strong></span><span>Rollback<strong>{{ state.report.rollback_result.status }}</strong></span><span>Overhead médio<strong>{{ state.report.runtime_overhead.average_cpu_percent.toFixed(2) }}%</strong></span></div><p class="safety-copy">{{ state.report.memory_low_changes.length }} alterações memory.low · {{ state.report.policy_transitions.length }} transições · {{ state.report.runtime_overhead.peak_open_files }} FDs no pico</p><code v-if="state.reportExportPath">{{ state.reportExportPath }}</code></section>
    </div>
  </div>
</template>
