import { WebLinksAddon } from '@xterm/addon-web-links'
import { WebglAddon } from '@xterm/addon-webgl'
import { Terminal } from '@xterm/xterm'
import type { FormEvent } from 'react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { Link, useParams } from 'react-router'
import { ThemeToggle } from '../components/BlueprintPrimitives.tsx'
import { wsProtocols } from '../lib/api.ts'
import { useTheme, XTERM_THEMES } from '../lib/theme.ts'

type Status = 'connecting' | 'open' | 'closed'
type SizeMode = 'fit' | 'fixed'

const MAX_BACKOFF_MS = 15_000
const RESIZE_THROTTLE_MS = 100
const MIN_COLS = 40
const MAX_COLS = 300
const MIN_ROWS = 12
const MAX_ROWS = 120
// Outer terminal frame padding + border allowance when computing auto-fit grid size.
const FRAME_INSET_PX = 24

const PRESETS: readonly { label: string; cols: number; rows: number }[] = [
  { label: '120×40', cols: 120, rows: 40 },
  { label: '140×40', cols: 140, rows: 40 },
  { label: '160×48', cols: 160, rows: 48 },
]

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v))
}

interface TermControl {
  applySize: (cols: number, rows: number, forceRedraw?: boolean) => void
  fitToViewport: () => void
  redraw: () => void
}

/**
 * One Terminal per page; output is written straight into xterm and never kept in
 * React state (AGENTS.md §2.1 / §5). The outer border tightly hugs the exact
 * Zellij `cols × rows` cell grid rather than stretching to the full viewport.
 */
export function SessionTerminal() {
  const { sessionId = '' } = useParams()
  const { resolved } = useTheme()
  const viewportRef = useRef<HTMLDivElement>(null)
  const hostRef = useRef<HTMLDivElement>(null)
  const termRef = useRef<Terminal | null>(null)
  const resolvedThemeRef = useRef(resolved)
  const ctlRef = useRef<TermControl | null>(null)
  const modeRef = useRef<SizeMode>('fit')

  const [status, setStatus] = useState<Status>('connecting')
  const [dims, setDims] = useState({ cols: 120, rows: 40 })
  const [sizeMode, setSizeMode] = useState<SizeMode>('fit')
  const [colsInput, setColsInput] = useState('120')
  const [rowsInput, setRowsInput] = useState('40')

  const syncDims = useCallback((cols: number, rows: number) => {
    setDims({ cols, rows })
    setColsInput(String(cols))
    setRowsInput(String(rows))
  }, [])

  useEffect(() => {
    resolvedThemeRef.current = resolved
    if (termRef.current) {
      termRef.current.options.theme = XTERM_THEMES[resolved]
    }
  }, [resolved])

  useEffect(() => {
    const viewport = viewportRef.current
    const host = hostRef.current
    if (!viewport || !host || !sessionId) return

    const term = new Terminal({
      cols: 120,
      rows: 40,
      cursorBlink: true,
      fontSize: 14,
      fontFamily:
        "'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
      scrollback: 5000,
      theme: XTERM_THEMES[resolvedThemeRef.current],
    })
    termRef.current = term
    term.loadAddon(new WebLinksAddon())
    term.open(host)
    try {
      const webgl = new WebglAddon()
      webgl.onContextLoss(() => webgl.dispose())
      term.loadAddon(webgl)
    } catch {
      // WebGL unavailable: fall back to the DOM renderer.
    }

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

    const measureFitDims = (): { cols: number; rows: number } | null => {
      const screen = host.querySelector<HTMLElement>('.xterm-screen')
      if (!screen || screen.offsetWidth <= 0 || screen.offsetHeight <= 0) return null
      const cellW = screen.offsetWidth / term.cols
      const cellH = screen.offsetHeight / term.rows
      if (cellW <= 0 || cellH <= 0) return null
      const availW = Math.max(0, viewport.clientWidth - FRAME_INSET_PX)
      const availH = Math.max(0, viewport.clientHeight - FRAME_INSET_PX)
      return {
        cols: clamp(Math.floor(availW / cellW), MIN_COLS, MAX_COLS),
        rows: clamp(Math.floor(availH / cellH), MIN_ROWS, MAX_ROWS),
      }
    }

    const sendResize = (cols: number, rows: number, force = false) => {
      if (!force && cols === lastCols && rows === lastRows) return
      lastCols = cols
      lastRows = rows
      if (term.cols !== cols || term.rows !== rows) {
        term.resize(cols, rows)
      }
      syncDims(cols, rows)
      if (ws?.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'resize', cols, rows }))
      }
    }

    const applySize = (rawCols: number, rawRows: number, forceRedraw = true) => {
      const cols = clamp(Math.round(rawCols), MIN_COLS, MAX_COLS)
      const rows = clamp(Math.round(rawRows), MIN_ROWS, MAX_ROWS)
      sendResize(cols, rows, true)
      if (forceRedraw && ws?.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'redraw' }))
      }
      term.focus()
    }

    const fitToViewport = (force = false) => {
      const proposed = measureFitDims()
      if (!proposed) return
      sendResize(proposed.cols, proposed.rows, force)
    }

    const redraw = () => {
      if (ws?.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'redraw' }))
      }
      term.focus()
    }

    ctlRef.current = {
      applySize,
      fitToViewport: () => {
        fitToViewport(true)
        redraw()
      },
      redraw,
    }

    fitToViewport(true)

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
        if (modeRef.current === 'fit') {
          fitToViewport(true)
        } else {
          sendResize(term.cols, term.rows, true)
        }
        socket.send(JSON.stringify({ type: 'redraw' }))
        term.focus()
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
      if (modeRef.current !== 'fit' || resizeTimer !== undefined) return
      resizeTimer = setTimeout(() => {
        resizeTimer = undefined
        if (modeRef.current === 'fit') {
          fitToViewport(false)
        }
      }, RESIZE_THROTTLE_MS)
    })
    observer.observe(viewport)

    connect()

    return () => {
      disposed = true
      ctlRef.current = null
      termRef.current = null
      clearTimeout(reconnectTimer)
      clearTimeout(resizeTimer)
      observer.disconnect()
      input.dispose()
      ws?.close()
      term.dispose() // disposes all loaded addons
    }
  }, [sessionId, syncDims])

  const handleFitClick = () => {
    modeRef.current = 'fit'
    setSizeMode('fit')
    ctlRef.current?.fitToViewport()
  }

  const handlePresetClick = (cols: number, rows: number) => {
    modeRef.current = 'fixed'
    setSizeMode('fixed')
    ctlRef.current?.applySize(cols, rows, true)
  }

  const handleApplyDims = (e: FormEvent) => {
    e.preventDefault()
    const c = Number(colsInput)
    const r = Number(rowsInput)
    if (!Number.isFinite(c) || !Number.isFinite(r)) return
    modeRef.current = 'fixed'
    setSizeMode('fixed')
    ctlRef.current?.applySize(c, r, true)
  }

  const statusColor =
    status === 'open' ? 'var(--allow)' : status === 'connecting' ? 'var(--warn)' : 'var(--deny)'

  return (
    <div
      className="flex h-full flex-col bg-[var(--bg)] text-[var(--text)]"
      data-status={status}
      data-cols={dims.cols}
      data-rows={dims.rows}
    >
      <header className="mc-header px-4 py-2">
        <div className="flex flex-wrap items-center gap-3 text-xs">
          <Link
            to="/"
            className="mc-mono font-medium text-[var(--text)] underline decoration-[var(--border-strong)] underline-offset-4 transition-colors hover:decoration-[var(--accent)]"
          >
            ← Sessions
          </Link>

          <span className="text-[var(--border-strong)]" aria-hidden="true">
            /
          </span>

          <span className="mc-mono max-w-[14rem] truncate text-[var(--text-2)]" title={sessionId}>
            {sessionId}
          </span>

          <span
            className="mc-mono inline-flex min-w-[11ch] items-center gap-1.5 border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5"
            style={{ color: statusColor }}
            data-testid="ws-status"
          >
            <span
              className="inline-block h-1.5 w-1.5 shrink-0"
              style={{ backgroundColor: statusColor }}
              aria-hidden="true"
            />
            {status}
          </span>

          <div className="ml-auto flex flex-wrap items-center gap-2">
            <div className="inline-flex items-center border border-[var(--border-strong)] bg-[var(--surface)]">
              <button
                type="button"
                onClick={handleFitClick}
                data-testid="size-fit"
                className={`mc-mono min-h-7 px-2.5 py-0.5 text-xs transition-colors ${
                  sizeMode === 'fit'
                    ? 'bg-[var(--ink)] text-[var(--ink-contrast)]'
                    : 'text-[var(--text-2)] hover:bg-[var(--bg-subtle)] hover:text-[var(--text)]'
                }`}
                title="Auto-fit terminal to browser window"
              >
                Fit
              </button>
              {PRESETS.map((p) => {
                const active = sizeMode === 'fixed' && dims.cols === p.cols && dims.rows === p.rows
                return (
                  <button
                    key={p.label}
                    type="button"
                    onClick={() => handlePresetClick(p.cols, p.rows)}
                    data-testid={`size-preset-${p.cols}x${p.rows}`}
                    className={`mc-mono mc-tabular min-h-7 border-l border-[var(--border)] px-2 py-0.5 text-xs transition-colors ${
                      active
                        ? 'bg-[var(--ink)] text-[var(--ink-contrast)]'
                        : 'text-[var(--text-2)] hover:bg-[var(--bg-subtle)] hover:text-[var(--text)]'
                    }`}
                  >
                    {p.label}
                  </button>
                )
              })}
            </div>

            <form onSubmit={handleApplyDims} className="inline-flex items-center gap-1">
              <span className="mc-field" data-error="Enter a column count from 40 to 300.">
                <input
                  type="number"
                  min={MIN_COLS}
                  max={MAX_COLS}
                  value={colsInput}
                  onChange={(e) => setColsInput(e.target.value)}
                  aria-label="Terminal columns"
                  data-testid="input-cols"
                  className="mc-input mc-mono mc-tabular min-h-7 w-14 px-1.5 py-0.5 text-center text-xs"
                />
              </span>
              <span className="text-[var(--text-3)]" aria-hidden="true">
                ×
              </span>
              <span className="mc-field" data-error="Enter a row count from 12 to 120.">
                <input
                  type="number"
                  min={MIN_ROWS}
                  max={MAX_ROWS}
                  value={rowsInput}
                  onChange={(e) => setRowsInput(e.target.value)}
                  aria-label="Terminal rows"
                  data-testid="input-rows"
                  className="mc-input mc-mono mc-tabular min-h-7 w-12 px-1.5 py-0.5 text-center text-xs"
                />
              </span>
              <button
                type="submit"
                data-testid="apply-dims"
                className="mc-btn mc-btn-compact"
                title="Apply cols × rows and redraw Zellij"
              >
                Apply
              </button>
            </form>

            <button
              type="button"
              onClick={() => ctlRef.current?.redraw()}
              data-testid="redraw-btn"
              className="mc-btn mc-btn-compact"
              title="Force full Zellij redraw"
              aria-label="Force full Zellij redraw"
            >
              ↻
            </button>

            <span
              className="mc-mono mc-tabular min-w-[7ch] text-right text-[var(--text-3)]"
              data-testid="term-dims"
            >
              {dims.cols}×{dims.rows}
            </span>

            <ThemeToggle compact />
          </div>
        </div>
      </header>

      <div
        ref={viewportRef}
        className="mc-scroll-pane flex min-h-0 flex-1 items-center justify-center overflow-auto p-3"
      >
        <div
          className="mc-frame mc-frame-static inline-flex h-fit w-fit p-2"
          style={{ backgroundColor: XTERM_THEMES[resolved].background }}
          data-testid="terminal-frame"
        >
          <span className="mc-corner mc-corner-tl" aria-hidden="true" />
          <span className="mc-corner mc-corner-tr" aria-hidden="true" />
          <span className="mc-corner mc-corner-br" aria-hidden="true" />
          <span className="mc-corner mc-corner-bl" aria-hidden="true" />
          <div ref={hostRef} className="inline-block" />
        </div>
      </div>
    </div>
  )
}
