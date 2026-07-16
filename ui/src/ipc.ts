import { invoke } from '@tauri-apps/api/core'

const VERSION = 'FENRIR_IPC_V1'
let nextId = 1
export type Request = { type: string; [key: string]: unknown }

type Envelope<T> = {
  version: string; id: number; ok: boolean; data?: T
  error?: { code: string; message: string; retriable: boolean }
}

export type Transport = <T>(request: Request) => Promise<T>

export const tauriTransport: Transport = async <T>(request: Request): Promise<T> => {
  const id = nextId++
  const response = await invoke<Envelope<T>>('fenrir_request', {
    envelope: { version: VERSION, id, request },
  })
  if (response.version !== VERSION || response.id !== id) throw new Error('Resposta IPC incompatível')
  if (!response.ok) throw new Error(response.error?.message ?? 'Solicitação recusada pelo backend')
  return response.data as T
}

let transport: Transport = tauriTransport
export function setTransport(value: Transport) { transport = value }
export function request<T>(value: Request): Promise<T> { return transport<T>(value) }
