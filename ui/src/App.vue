<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import DashboardView from './views/DashboardView.vue'
import SessionsView from './views/SessionsView.vue'
import DiagnosticsView from './views/DiagnosticsView.vue'
import { setUiVisibility, startPolling, state, stopPolling } from './store'
import { configureCloseBehavior, exitCompletely, exitInterface, getTrayStatus, hideInterface, listenCloseRequest, listenCompleteExitRequest, listenVisibility, type CloseBehavior } from './desktop'
import type { UnlistenFn } from '@tauri-apps/api/event'

const view = ref<'dashboard' | 'sessions' | 'diagnostics'>('dashboard')
const unlisteners: UnlistenFn[] = []

onMounted(async () => {
  startPolling()
  const saved = (localStorage.getItem('fenrir-close-behavior') ?? 'minimize-to-tray') as CloseBehavior
  state.closeBehavior = saved
  try {
    const tray = await getTrayStatus()
    state.trayAvailable = tray.available
    setUiVisibility(tray.visibility)
    await configureCloseBehavior(saved)
    unlisteners.push(await listenVisibility(setUiVisibility))
    unlisteners.push(await listenCloseRequest(async () => {
      if (state.trayAvailable && window.confirm('Ocultar o Fenrir na bandeja? Cancelar oferece encerrar apenas a interface.')) await hideInterface()
      else if (window.confirm('Encerrar a interface e manter o daemon e a proteção ativos?')) await exitInterface()
    }))
    unlisteners.push(await listenCompleteExitRequest(async () => {
      if (!window.confirm('Finalizar a sessão, aguardar rollback e sair completamente da interface? O serviço continuará instalado.')) return
      try { await exitCompletely() } catch (error) { state.lastError = error instanceof Error ? error.message : String(error) }
    }))
  } catch {
    state.trayAvailable = false
  }
})
onBeforeUnmount(() => { stopPolling(); unlisteners.splice(0).forEach((unlisten) => unlisten()) })

async function keepProtectionAndExit() {
  if (!window.confirm('Encerrar somente a interface? O daemon e a sessão continuarão ativos.')) return
  await exitInterface()
}
</script>

<template>
  <div class="shell">
    <header class="topbar">
      <div class="brand"><div class="mark" aria-hidden="true">F</div><div><strong>FENRIR</strong><span>GAME SESSION</span></div></div>
      <nav aria-label="Navegação principal"><button :class="{ active: view === 'dashboard' }" @click="view = 'dashboard'">Dashboard</button><button :class="{ active: view === 'sessions' }" @click="view = 'sessions'">Sessões</button><button :class="{ active: view === 'diagnostics' }" @click="view = 'diagnostics'">Diagnósticos</button></nav>
      <div class="connection"><span class="status-dot" :data-state="state.connected ? 'connected' : 'disconnected'"></span><div><strong>{{ state.connected ? (state.stale ? 'DADOS OBSOLETOS' : 'DAEMON CONECTADO') : 'DAEMON DESCONECTADO' }}</strong><span>{{ state.connected ? 'IPC Unix privado' : (state.lastError || 'tentando reconectar…') }}</span></div></div>
    </header>
    <div v-if="state.stale" class="stale-banner" role="status">Dados congelados — o daemon não respondeu. A interface tentará reconectar com backoff.</div>
    <main><DashboardView v-if="view === 'dashboard'" /><SessionsView v-else-if="view === 'sessions'" /><DiagnosticsView v-else /></main>
    <footer><span>Fenrir {{ state.snapshot?.runtime.mode ?? 'idle' }}</span><span>UI {{ state.uiVisibility }} · polling {{ state.lastPollIntervalMs || '—' }} ms</span><span>Tray {{ state.trayAvailable ? 'disponível' : 'fallback' }}</span><button class="footer-action" @click="keepProtectionAndExit">Encerrar interface e manter proteção</button></footer>
  </div>
</template>
