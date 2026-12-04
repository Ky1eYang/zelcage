import { expect, test } from '@playwright/test'
import { spawn, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import path from 'node:path'

const REPO_ROOT = path.resolve(import.meta.dirname, '../..')
const TOKEN = 'playwright-e2e-gateway-token'

async function freePort(): Promise<number> {
  return await new Promise((resolve, reject) => {
    const srv = net.createServer()
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address()
      if (!addr || typeof addr === 'string') {
        srv.close()
        reject(new Error('no port'))
        return
      }
      const p = addr.port
      srv.close(() => resolve(p))
    })
  })
}

async function waitHealth(baseUrl: string): Promise<void> {
  for (let i = 0; i < 40; i++) {
    try {
      const r = await fetch(`${baseUrl}/healthz`)
      if (r.ok) return
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 150))
  }
  throw new Error('gateway never became healthy')
}

async function mcpTool(
  baseUrl: string,
  id: number,
  name: string,
  args: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  const res = await fetch(`${baseUrl}/mcp`, {
    method: 'POST',
    headers: {
      Authorization: `Bearer ${TOKEN}`,
      Accept: 'application/json, text/event-stream',
      'Content-Type': 'application/json',
    },
    body: JSON.stringify({
      jsonrpc: '2.0',
      id,
      method: 'tools/call',
      params: { name, arguments: args },
    }),
  })
  expect(res.status).toBe(200)
  const json = (await res.json()) as {
    error?: unknown
    result?: { structuredContent?: Record<string, unknown> }
  }
  expect(json.error).toBeUndefined()
  return json.result?.structuredContent ?? {}
}

test('Dashboard lifecycle, cgroup metrics, co-screen focus/viewport protection, and handoff', async ({
  page,
}) => {
  const tag = Date.now().toString(36)
  const tmpDir = fs.mkdtempSync(`/tmp/zcw-${tag}-`)
  const wsDir = path.join(tmpDir, 'ws')
  fs.mkdirSync(wsDir, { recursive: true })

  const port = await freePort()
  const baseUrl = `http://127.0.0.1:${port}`
  const gwBin = path.join(REPO_ROOT, 'target/debug/zelcage-gateway')
  const initBin = path.join(REPO_ROOT, 'target/debug/zelcage-sandbox-init')
  const wasmBin = path.join(
    REPO_ROOT,
    'target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm',
  )
  const webDist = path.join(REPO_ROOT, 'web/dist')

  const child: ChildProcess = spawn(
    gwBin,
    [
      '--listen',
      `127.0.0.1:${port}`,
      '--token',
      TOKEN,
      '--db-path',
      path.join(tmpDir, 'gw.db'),
      '--plugin-wasm',
      wasmBin,
      '--init-bin',
      initBin,
      '--web-dir',
      webDist,
      '--allowed-root',
      tmpDir,
    ],
    { stdio: ['ignore', 'pipe', 'pipe'] },
  )

  let createdSessionId: string | null = null

  try {
    await waitHealth(baseUrl)

    // 1. Sign in via Dashboard
    await page.goto(baseUrl)
    await page.getByPlaceholder('Gateway token').fill(TOKEN)
    await page.getByRole('button', { name: 'Sign in' }).click()
    await expect(page.getByRole('heading', { name: 'zelcage Sessions' })).toBeVisible()

    // 2. Create session from Dashboard form
    await page.getByLabel('Workspace').fill(wsDir)
    await page.getByLabel('Name').fill('pw-co-screen')
    await page.getByRole('button', { name: 'Create' }).click()

    const row = page.locator('tbody tr[data-session-id]').first()
    await expect(row).toBeVisible({ timeout: 20_000 })
    createdSessionId = await row.getAttribute('data-session-id')
    expect(createdSessionId).toBeTruthy()
    const sid = createdSessionId as string

    // Wait for live cgroup memory / CPU / PIDs readouts
    await expect(row.getByTestId('cell-memory')).toContainText('MiB', { timeout: 10_000 })
    await expect(row.getByTestId('cell-pids')).not.toHaveText('—')

    // 3. Navigate to /session/:sessionId terminal
    await row.locator('a').click()
    await expect(page.getByTestId('ws-status')).toHaveText('open', { timeout: 15_000 })
    const termWrap = page.locator('[data-status="open"]')
    const initialCols = await termWrap.getAttribute('data-cols')
    const initialRows = await termWrap.getAttribute('data-rows')
    expect(Number(initialCols)).toBeGreaterThanOrEqual(40)
    expect(Number(initialRows)).toBeGreaterThanOrEqual(12)

    // Discover P1 via MCP get_topology
    const topo1 = (await mcpTool(baseUrl, 1, 'get_topology', { session_id: sid })) as {
      tabs: Array<{ tab_id: number; panes: Array<{ pane_id: number; is_focused: boolean }> }>
    }
    const tabId = topo1.tabs[0]?.tab_id ?? 0
    const pane1 = topo1.tabs[0]?.panes[0]?.pane_id ?? 0

    // 4. MCP opens P2 (--no-focus) and runs CPU/memory workload + snapshot/screenshot
    const newPane = await mcpTool(baseUrl, 2, 'action', {
      session_id: sid,
      tab_id: tabId,
      op: 'new_pane',
      direction: 'right',
    })
    const pane2 = Number(newPane['pane_id'])
    expect(pane2).not.toBe(pane1)

    await mcpTool(baseUrl, 3, 'run_command', {
      session_id: sid,
      pane_id: pane2,
      command: 'echo CO_SCREEN_P2_OK',
      wait: { mode: 'regex', regex: 'CO_SCREEN_P2_OK', timeout_ms: 5000 },
    })
    await mcpTool(baseUrl, 4, 'snapshot', { session_id: sid, pane_id: pane2 })
    const shot = await mcpTool(baseUrl, 5, 'screenshot', {
      session_id: sid,
      pane_id: pane2,
      format: 'png',
      include_text_preview: true,
    })
    expect(typeof shot['data_base64']).toBe('string')

    // Verify browser viewport dimensions did NOT jump and P1 stayed focused
    expect(await termWrap.getAttribute('data-cols')).toBe(initialCols)
    expect(await termWrap.getAttribute('data-rows')).toBe(initialRows)
    const topo2 = (await mcpTool(baseUrl, 6, 'get_topology', { session_id: sid })) as {
      tabs: Array<{ panes: Array<{ pane_id: number; is_focused: boolean }> }>
    }
    const p1After = topo2.tabs[0]?.panes.find((p) => p.pane_id === pane1)
    expect(p1After?.is_focused).toBe(true)

    // 5. Human-agent handoff: MCP starts interactive prompt on P1, human types 'y' + Enter in browser xterm
    await mcpTool(baseUrl, 7, 'run_command', {
      session_id: sid,
      pane_id: pane1,
      command: "read -p 'Continue? [y/n] ' a && echo PW_ACK:$a",
      wait: { mode: 'regex', regex: 'Continue\\? \\[y/n\\]', timeout_ms: 5000 },
    })
    await page.locator('.xterm-helper-textarea').focus()
    await page.keyboard.type('y')
    await page.keyboard.press('Enter')

    const waited = await mcpTool(baseUrl, 8, 'wait_for', {
      session_id: sid,
      pane_id: pane1,
      wait: { mode: 'regex', regex: 'PW_ACK:y', timeout_ms: 5000 },
    })
    expect(waited['wait_status']).toBe('matched')

    // 6. Back to Dashboard and Destroy session
    await page.getByRole('link', { name: '← Sessions' }).click()
    const destroyBtn = page
      .locator(`tr[data-session-id="${sid}"]`)
      .getByRole('button', { name: 'Destroy' })
    await expect(destroyBtn).toBeVisible()
    await destroyBtn.click()
    await expect(page.locator(`tr[data-session-id="${sid}"]`)).toHaveCount(0, { timeout: 15_000 })
    createdSessionId = null
  } finally {
    if (createdSessionId) {
      await fetch(`${baseUrl}/api/sessions/${createdSessionId}`, {
        method: 'DELETE',
        headers: { Authorization: `Bearer ${TOKEN}` },
      }).catch(() => undefined)
    }
    child.kill('SIGTERM')
    await new Promise((r) => setTimeout(r, 300))
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})
