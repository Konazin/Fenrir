import { afterEach } from 'vitest'
import { stopPolling } from '../store'

Object.defineProperty(window, 'matchMedia', {
  writable: true,
  value: () => ({ matches: false, media: '', onchange: null, addListener: () => undefined, removeListener: () => undefined, addEventListener: () => undefined, removeEventListener: () => undefined, dispatchEvent: () => false }),
})

afterEach(() => stopPolling())
