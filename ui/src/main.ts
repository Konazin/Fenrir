import { createApp } from 'vue'
import App from './App.vue'
import './style.css'
import 'uplot/dist/uPlot.min.css'

if (import.meta.env.DEV && new URLSearchParams(location.search).has('demo')) {
  const { demoTransport } = await import('./demo')
  const { setTransport } = await import('./ipc')
  setTransport(demoTransport)
}

createApp(App).mount('#app')
