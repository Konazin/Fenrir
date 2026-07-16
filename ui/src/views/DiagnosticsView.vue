<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { exportDiagnostic, runDoctor, state } from '../store'
import { applyStartupPreference, configureCloseBehavior, type CloseBehavior } from '../desktop'

const closeBehavior = ref<CloseBehavior>('minimize-to-tray')
const notifications = ref(false)
const startup = ref('nothing')
onMounted(() => {
  closeBehavior.value = (localStorage.getItem('fenrir-close-behavior') ?? state.closeBehavior) as CloseBehavior
  notifications.value = localStorage.getItem('fenrir-alert-notifications') === 'true'
  startup.value = localStorage.getItem('fenrir-startup-preference') ?? 'nothing'
})
async function savePreferences() {
  if (notifications.value && typeof Notification !== 'undefined' && Notification.permission === 'default') await Notification.requestPermission()
  localStorage.setItem('fenrir-close-behavior', closeBehavior.value)
  localStorage.setItem('fenrir-alert-notifications', String(notifications.value))
  localStorage.setItem('fenrir-startup-preference', startup.value)
  state.closeBehavior = closeBehavior.value
  await configureCloseBehavior(closeBehavior.value).catch(() => undefined)
  try { await applyStartupPreference(startup.value) } catch (error) { state.lastError = error instanceof Error ? error.message : String(error) }
}
</script>

<template>
  <div class="diagnostics-grid">
    <section class="panel profile-panel"><div class="panel-head"><div><p class="eyebrow">AMBIENTE SANITIZADO</p><h2>Perfil de compatibilidade</h2></div><button @click="runDoctor">Executar doctor</button></div>
      <div v-if="state.doctor" class="profile"><span class="compatibility">{{ state.doctor.profile.compatibility }}</span><h3>{{ state.doctor.profile.distribution ?? 'Distribuição não identificada' }}</h3><p>Kernel {{ state.doctor.profile.kernel_release }} · systemd {{ state.doctor.profile.systemd_version ?? 'indisponível' }}</p><dl class="profile-grid"><div><dt>Controller memory</dt><dd>{{ state.doctor.profile.memory_controller }}</dd></div><div><dt>Delegação</dt><dd>{{ state.doctor.profile.delegation }}</dd></div><div><dt>PSI global / cgroup</dt><dd>{{ state.doctor.profile.psi_global }} / {{ state.doctor.profile.psi_cgroup }}</dd></div><div><dt>Namespace cgroup</dt><dd>{{ state.doctor.profile.cgroup_namespace ? 'restrito' : 'host' }}</dd></div><div><dt>LSM</dt><dd>{{ state.doctor.profile.lsm.join(', ') || 'não detectado' }}</dd></div></dl><ul><li v-for="reason in state.doctor.profile.reasons" :key="reason">{{ reason }}</li></ul></div><p v-else class="empty">Execute o doctor para coletar o perfil somente leitura.</p>
    </section>
    <section class="panel doctor-panel"><div class="panel-head"><div><p class="eyebrow">DOCTORS</p><h2>Gates e recursos</h2></div></div><div class="check-list"><div v-for="check in state.doctor?.checks ?? []" :key="check.name" class="check-row"><span class="check-status" :data-status="check.status">{{ check.status }}</span><strong>{{ check.name }}</strong><p>{{ check.detail }}</p></div></div></section>
    <section class="panel export-panel"><div><p class="eyebrow">EXPORTAÇÃO PRIVADA</p><h2>Diagnóstico para QA</h2><p>O daemon escolhe um arquivo 0600 dentro do runtime privado; a UI não fornece caminhos.</p></div><button @click="exportDiagnostic">Exportar diagnóstico</button><code v-if="state.exportPath">{{ state.exportPath }}</code></section>
    <section class="panel preferences-panel"><div class="panel-head"><div><p class="eyebrow">BANDEJA E BAIXO CONSUMO</p><h2>Preferências explícitas</h2></div><span class="badge">Tray {{ state.trayAvailable ? 'disponível' : 'indisponível · fallback seguro' }}</span></div><div class="preferences-grid"><label>Ao fechar<select v-model="closeBehavior"><option value="minimize-to-tray">Minimizar para bandeja</option><option value="exit-interface">Sair da UI mantendo daemon</option><option value="ask-always">Perguntar sempre</option></select></label><label>Inicialização<select v-model="startup"><option value="nothing">Não iniciar nada automaticamente</option><option value="daemon">Iniciar daemon no login</option><option value="ui">Iniciar UI no login</option><option value="hidden">Iniciar UI oculta na bandeja</option><option value="alert-only">Abrir UI apenas quando houver alerta</option></select></label><label class="check-preference"><input v-model="notifications" type="checkbox" /> Notificação desktop leve em Critical/Emergency (rate limit de 5 min)</label></div><p v-if="!state.trayAvailable" class="notice">AppIndicator não foi disponibilizado pelo desktop. Fechar nunca para o daemon; “minimizar para bandeja” usa o fallback de encerrar somente a interface.</p><div class="diagnostic-summary"><span>Perfil de RAM<strong>{{ state.snapshot?.machine_recommendation.tier ?? '—' }}</strong></span><span>Preset recomendado<strong>{{ state.snapshot?.machine_recommendation.default_preset ?? '—' }}</strong></span><span>CPU daemon<strong :class="{ hot: (state.snapshot?.fenrir_cpu_percent ?? 0) > 5 }">{{ state.snapshot?.fenrir_cpu_percent.toFixed(2) ?? '—' }}%</strong></span><span>Fila<strong :class="{ hot: (state.snapshot?.event_queue_len ?? 0) > 150 }">{{ state.snapshot?.event_queue_len ?? '—' }} / 200</strong></span></div><button @click="savePreferences">Salvar preferências</button><p class="safety-copy">Nenhuma opção de inicialização é habilitada até salvar explicitamente. O daemon continua sendo a única autoridade de lifecycle e rollback.</p></section>
    <section class="panel resource-alerts"><div class="panel-head"><div><p class="eyebrow">VM / CPU LIMITADA</p><h2>Alertas de overhead</h2></div><span class="badge">{{ state.snapshot?.machine_recommendation.logical_cpus ?? '—' }} CPUs</span></div><p v-if="state.snapshot?.machine_recommendation.cpu_warning" class="notice">{{ state.snapshot.machine_recommendation.cpu_warning }}</p><p :class="{ 'danger-copy': (state.snapshot?.snapshot_scan_duration_ms ?? 0) > 1000 }">Snapshot IPC: {{ state.snapshot?.snapshot_scan_duration_ms ?? '—' }} ms · CPU daemon: {{ state.snapshot?.fenrir_cpu_percent?.toFixed(2) ?? '—' }}% · fila {{ state.snapshot?.event_queue_len ?? '—' }}/200.</p><p v-if="(state.snapshot?.snapshot_scan_duration_ms ?? 0) > 1000 || (state.snapshot?.fenrir_cpu_percent ?? 0) > 5 || (state.snapshot?.event_queue_len ?? 0) > 150" class="danger-copy">Overhead desproporcional detectado; o daemon mantém rollback prioritário, mas a configuração deve ser investigada.</p></section>
  </div>
</template>
