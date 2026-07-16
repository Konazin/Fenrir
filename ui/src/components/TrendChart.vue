<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import uPlot from 'uplot'

const props = defineProps<{ points: [number, number, number][]; labels: [string, string]; colors: [string, string]; bytes?: boolean }>()
const root = ref<HTMLElement>()
let plot: uPlot | undefined

function data(): uPlot.AlignedData {
  return [
    props.points.map((point) => point[0] / 1000),
    props.points.map((point) => point[1]),
    props.points.map((point) => point[2]),
  ]
}

function render() {
  if (!root.value) return
  if (!plot) {
    plot = new uPlot({
      width: Math.max(300, root.value.clientWidth), height: 156,
      cursor: { drag: { x: false, y: false } },
      legend: { show: true },
      axes: [{ stroke: '#657083', grid: { stroke: '#202936' } }, { stroke: '#657083', grid: { stroke: '#202936' }, values: (_u, values) => values.map((value) => props.bytes ? compactBytes(value) : value.toFixed(1)) }],
      series: [{}, { label: props.labels[0], stroke: props.colors[0], width: 2 }, { label: props.labels[1], stroke: props.colors[1], width: 2, dash: [6, 4] }],
    }, data(), root.value)
  } else plot.setData(data())
}

function compactBytes(value: number) { return `${(value / 1_073_741_824).toFixed(1)}G` }
watch(() => props.points.length, render)
onMounted(render)
onBeforeUnmount(() => plot?.destroy())
</script>

<template><div ref="root" class="chart" aria-label="Gráfico histórico limitado"></div></template>
