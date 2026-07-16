import { mkdir } from 'node:fs/promises'
import { chromium } from 'playwright'

const output = new URL('../screenshots/', import.meta.url)
await mkdir(output, { recursive: true })
const browser = await chromium.launch({ headless: true })
const page = await browser.newPage({ viewport: { width: 1366, height: 768 }, deviceScaleFactor: 1 })

await page.goto('http://127.0.0.1:1420/?demo=1', { waitUntil: 'networkidle' })
await page.waitForTimeout(1200)
await page.screenshot({ path: new URL('dashboard-1366x768.png', output).pathname })

await page.getByRole('button', { name: 'Sessões' }).click()
await page.getByRole('button', { name: /qa-steam-28471/ }).click()
await page.getByRole('button', { name: 'Calcular no backend' }).click()
await page.waitForTimeout(500)
await page.screenshot({ path: new URL('session-memory-low-1366x768.png', output).pathname })

await page.getByRole('button', { name: 'Diagnósticos' }).click()
await page.getByRole('button', { name: 'Executar doctor' }).click()
await page.waitForTimeout(500)
await page.screenshot({ path: new URL('diagnostics-1366x768.png', output).pathname })
await browser.close()
