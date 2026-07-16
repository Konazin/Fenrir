import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'

export type UiVisibility = 'visible' | 'minimized' | 'hidden'
export type CloseBehavior = 'minimize-to-tray' | 'exit-interface' | 'ask-always'

export async function getTrayStatus() {
  return invoke<{ available: boolean; close_behavior: CloseBehavior; visibility: UiVisibility }>('tray_status')
}

export async function configureCloseBehavior(behavior: CloseBehavior) {
  await invoke('configure_close_behavior', { behavior })
}
export async function applyStartupPreference(preference: string) {
  await invoke('apply_startup_preference', { preference })
}

export async function updateTraySummary(summary: {
  policy: string | null; session: string | null; session_id: string | null
  mode: string | null; active: boolean
}) {
  await invoke('update_tray_summary', summary)
}

export async function exitInterface() { await invoke('exit_interface') }
export async function hideInterface() { await invoke('hide_interface') }
export async function exitCompletely() { await invoke('exit_completely') }

export function listenVisibility(handler: (visibility: UiVisibility) => void): Promise<UnlistenFn> {
  return listen<UiVisibility>('fenrir-ui-visibility', (event) => handler(event.payload))
}

export function listenCloseRequest(handler: () => void): Promise<UnlistenFn> {
  return listen('fenrir-close-requested', handler)
}

export function listenCompleteExitRequest(handler: () => void): Promise<UnlistenFn> {
  return listen('fenrir-confirm-complete-exit', handler)
}
