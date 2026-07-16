/* global process, Buffer */
import net from 'node:net'

const request = JSON.parse(process.argv[2] ?? '{"type":"GetStatus"}')
const uid = process.getuid()
const base = process.env.XDG_RUNTIME_DIR || `/tmp/fenrir-${uid}`
const socket = `${base}/fenrir/fenrir.sock`
const payload = Buffer.from(JSON.stringify({ version: 'FENRIR_IPC_V1', id: 1, request }))
if (payload.length === 0 || payload.length > 64 * 1024) throw new Error('IPC payload outside safe limit')
const frame = Buffer.allocUnsafe(payload.length + 4)
frame.writeUInt32BE(payload.length, 0)
payload.copy(frame, 4)

const response = await new Promise((resolve, reject) => {
  const client = net.createConnection(socket)
  const chunks = []
  let size = 0
  client.setTimeout(2000)
  client.on('connect', () => client.write(frame))
  client.on('data', (chunk) => {
    chunks.push(chunk)
    size += chunk.length
    const data = Buffer.concat(chunks, size)
    if (data.length < 4) return
    const length = data.readUInt32BE(0)
    if (length === 0 || length > 64 * 1024) return reject(new Error('IPC response outside safe limit'))
    if (data.length >= length + 4) {
      client.end()
      resolve(JSON.parse(data.subarray(4, length + 4).toString('utf8')))
    }
  })
  client.on('timeout', () => reject(new Error('IPC timeout')))
  client.on('error', reject)
})

const fields = process.argv[3]?.split(',').filter(Boolean)
if (fields?.length) {
  const values = fields.map((field) => field.split('.').reduce((value, key) => value?.[key], response))
  process.stdout.write(`${values.join('\t')}\n`)
} else {
  process.stdout.write(`${JSON.stringify(response)}\n`)
}
