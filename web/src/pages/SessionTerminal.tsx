import { FitAddon } from '@xterm/addon-fit'
import { WebLinksAddon } from '@xterm/addon-web-links'
import { WebglAddon } from '@xterm/addon-webgl'
import { Terminal } from '@xterm/xterm'
import { useEffect, useRef, useState } from 'react'
import { Link, useParams } from 'react-router'
import { wsProtocols } from '../lib/api.ts'

type Status = 'connecting' | 'open' | 'closed'

const MAX_BACKOFF_MS = 15_000
const RESIZE_THROTTLE_MS = 100

/**
 * One Terminal per page; output is written straight into xterm and never kept in
 * React state (AGENTS.md §2.1 / §5). Reconnects with capped, jittered backoff and
 * asks the server for a full redraw after reconnecting.
 */
export function SessionTerminal() {
  const { sessionId = '' } = useParams()
  const hostRef = useRef<HTMLDivElement>(null)
  const [status, setStatus] = useState<Status>('connecting')
  const [dims, setDims] = useState({ cols: 0, rows: 0 })

  useEffect(() => {
    const host = hostRef.current
    if (!host || !sessionId) return

    const term = new Terminal({ cursorBlink: true, fontSize: 14, scrollback: 5000 })
    const fit = new FitAddon()
    term.loadAddon(fit)
    term.loadAddon(new WebLinksAddon())
    term.open(host)
    try {
      const webgl = new WebglAddon()
      webgl.onContextLoss(() => webgl.dispose())
      term.loadAddon(webgl)
    } catch {
      // WebGL unavailable: fall back to the DOM renderer.
    }
    fit.fit()
    setDims({ cols: term.cols, rows: term.rows })

    // Let the browser keep common shortcuts instead of sending them to the PTY.
    term.attachCustomKeyEventHandler(
      (e) => !(e.ctrlKey && e.shiftKey && (e.key === 'C' || e.key === 'V')),
    )

    let ws: WebSocket | null = null
    let disposed = false
    let attempt = 0
    let reconnectTimer: ReturnType<typeof setTimeout> | undefined
    let lastCols = term.cols
    let lastRows = term.rows
    const encoder = new TextEncoder()

    const sendResize = (force = false) => {
      if (!force && term.cols === lastCols && term.rows === lastRows) return
      lastCols = term.cols
      lastRows = term.rows
      setDims({ cols: term.cols, rows: term.rows })
      if (ws?.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }))
      }
    }

    const connect = () => {
      setStatus('connecting')
      const proto = location.protocol === 'https:' ? 'wss' : 'ws'
      const socket = new WebSocket(
        `${proto}://${location.host}/ws/session/${encodeURIComponent(sessionId)}`,
        wsProtocols(),
      )
      socket.binaryType = 'arraybuffer'
      socket.onopen = () => {
        attempt = 0
        setStatus('open')
        sendResize(true)
        socket.send(JSON.stringify({ type: 'redraw' }))
      }
      socket.onmessage = (ev: MessageEvent<ArrayBuffer | string>) => {
        term.write(typeof ev.data === 'string' ? ev.data : new Uint8Array(ev.data))
      }
      socket.onclose = () => {
        setStatus('closed')
        if (disposed) return
        const base = Math.min(MAX_BACKOFF_MS, 500 * 2 ** attempt)
        attempt += 1
        reconnectTimer = setTimeout(connect, base / 2 + Math.random() * (base / 2))
      }
      ws = socket
    }

    const input = term.onData((data) => {
      if (ws?.readyState === WebSocket.OPEN) ws.send(encoder.encode(data))
    })

    let resizeTimer: ReturnType<typeof setTimeout> | undefined
    const observer = new ResizeObserver(() => {
      if (resizeTimer !== undefined) return
      resizeTimer = setTimeout(() => {
        resizeTimer = undefined
        fit.fit()
        sendResize(false)
      }, RESIZE_THROTTLE_MS)
    })
    observer.observe(host)

    connect()

    return () => {
      disposed = true
      clearTimeout(reconnectTimer)
      clearTimeout(resizeTimer)
      observer.disconnect()
      input.dispose()
      ws?.close()
      term.dispose() // disposes all loaded addons
    }
  }, [sessionId])

  return (
    <div
      className="flex h-full flex-col bg-black"
      data-status={status}
      data-cols={dims.cols}
      data-rows={dims.rows}
    >
      <header className="flex items-center gap-4 px-3 py-1 text-xs text-slate-300">
        <Link to="/" className="underline">
          ← Sessions
        </Link>
        <span className="font-mono">{sessionId}</span>
        <span data-testid="ws-status">{status}</span>
        <span className="ml-auto font-mono text-slate-400" data-testid="term-dims">
          {dims.cols}×{dims.rows}
        </span>
      </header>
      <div ref={hostRef} className="min-h-0 flex-1" />
    </div>
  )
}
