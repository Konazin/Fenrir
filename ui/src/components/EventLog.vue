<script setup lang="ts">
import { computed, ref } from 'vue'
import type { EventItem } from '../types'

const props = defineProps<{ events: EventItem[] }>()
const search = ref('')
const level = ref('all')
const paused = ref(false)
const frozen = ref<EventItem[]>([])
const visible = computed(() => {
  const source = paused.value ? frozen.value : props.events
  const needle = search.value.toLowerCase()
  return source.filter((event) => (level.value === 'all' || event.level === level.value) && `${event.kind} ${event.message}`.toLowerCase().includes(needle)).slice(-200).reverse()
})

function togglePause() { if (!paused.value) frozen.value = [...props.events]; paused.value = !paused.value }
function exportEvents() {
  const blob = new Blob([JSON.stringify(visible.value, null, 2)], { type: 'application/json' })
  const link = document.createElement('a'); link.href = URL.createObjectURL(blob); link.download = 'fenrir-events.json'; link.click(); URL.revokeObjectURL(link.href)
}
</script>

<template>
  <section class="panel event-panel">
    <div class="panel-head"><div><p class="eyebrow">EVENTOS</p><h2>Log limitado</h2></div><span class="count">{{ visible.length }} / 200</span></div>
    <div class="toolbar">
      <input v-model="search" aria-label="Buscar eventos" placeholder="Buscar evento…" />
      <select v-model="level" aria-label="Filtrar nível"><option value="all">Todos</option><option>info</option><option>warn</option><option>error</option></select>
      <button class="ghost" @click="togglePause">{{ paused ? 'Retomar' : 'Pausar' }}</button>
      <button class="ghost" @click="exportEvents">Exportar</button>
    </div>
    <div class="event-list">
      <p v-if="!visible.length" class="empty">Nenhum evento neste filtro.</p>
      <div v-for="event in visible" :key="`${event.unix_millis}-${event.message}`" class="event-row">
        <span class="severity" :data-level="event.level">{{ event.level.toUpperCase() }}</span>
        <time>{{ new Date(Number(event.unix_millis)).toLocaleTimeString() }}</time><strong>{{ event.kind }}</strong><span>{{ event.message }}</span>
      </div>
    </div>
  </section>
</template>
