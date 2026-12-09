import { useQuery } from '@tanstack/react-query'
import { WebLinksAddon } from '@xterm/addon-web-links'
import { WebglAddon } from '@xterm/addon-webgl'
import { Terminal } from '@xterm/xterm'
import type { FormEvent } from 'react'
import { useEffect, useId, useRef, useState } from 'react'
import { Link, useParams } from 'react-router'
import { ThemeToggle } from '../components/BlueprintPrimitives.tsx'
import { SessionNetworkModal } from '../components/NetworkPolicyPanel.tsx'
import { getSessionNetwork, wsProtocols } from '../lib/api.ts'
import { formatNetworkModeLabel, networkModeTone } from '../lib/network.ts'
import { useTheme, XTERM_THEMES } from '../lib/theme.ts'

type Status = 'connecting' | 'open' | 'closed'
type SizeMode = 'fit' | 'fixed'

const MAX_BACKOFF_MS = 15_000
const RESIZE_THROTTLE_MS = 100
const MIN_COLS = 40
const MAX_COLS = 300
const MIN_ROWS = 12
const MAX_ROWS = 120

const PRESETS: readonly { label: string; cols: number; rows: number }[] = [
  { label: '120×40', cols: 120, rows: 40 },
  { label: '140×40', cols: 140, rows: 40 },
  { label: '160×48', cols: 160, rows: 48 },
]

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v))
}

interface CellSize {
  width: number
  height: number
}

/** xterm's font-metric cell, independent of the current grid's rounded pixel size. */
function readCellSize(term: Terminal): CellSize | null {
  const core = (
    term as Terminal & {
      _core?: {
        _renderService?: {
          dimensions?: { css?: { cell?: { width: number; height: number } } }
        }
      }
    }
  )._core
  const cell = core?._renderService?.dimensions?.css?.cell
  if (!cell || cell.width <= 0 || cell.height <= 0) return null
  return { width: cell.width, height: cell.height }
}

function contentBox(el: HTMLElement): { width: number; height: number } {
  const style = getComputedStyle(el)
  const padX = parseFloat(style.paddingLeft) + parseFloat(style.paddingRight)
  const padY = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom)
  return {
    width: Math.max(0, el.clientWidth - padX),
    height: Math.max(0, el.clientHeight - padY),
  }
}

function chrome(el: HTMLElement): { x: number; y: number } {
  const style = getComputedStyle(el)
  return {
    x:
      parseFloat(style.paddingLeft) +
      parseFloat(style.paddingRight) +
      parseFloat(style.borderLeftWidth) +
      parseFloat(style.borderRightWidth),
    y:
      parseFloat(style.paddingTop) +
      parseFloat(style.paddingBottom) +
      parseFloat(style.borderTopWidth) +
      parseFloat(style.borderBottomWidth),
  }
}

interface FitSample {
  cols: number
  rows: number
  boxW: number
  boxH: number
  cellW: number
  cellH: number
}

/**
 * Keep the previous grid when the container only moved by a fraction of a cell
 * and the proposal flipped by a single row or column. That boundary is what
 * makes fit bounce (for example 234×55 ↔ 234×54) and shake the page.
 */
function isBoundaryFlicker(prev: FitSample, next: FitSample): boolean {
  if (prev.cellW !== next.cellW || prev.cellH !== next.cellH) return false
  const boxNoise =
    Math.abs(next.boxW - prev.boxW) < next.cellW * 0.5 &&
    Math.abs(next.boxH - prev.boxH) < next.cellH * 0.5
  const oneCell =
    Math.abs(next.cols - prev.cols) <= 1 &&
    Math.abs(next.rows - prev.rows) <= 1 &&
    (next.cols !== prev.cols || next.rows !== prev.rows)
  return boxNoise && oneCell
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
  const [networkOpen, setNetworkOpen] = useState(false)
  const { data: sessionNetwork } = useQuery({
    queryKey: ['session-network', sessionId],
    queryFn: ({ signal }) => getSessionNetwork(sessionId, signal),
    enabled: Boolean(sessionId),
    staleTime: 10_000,
  })
  const resolvedThemeRef = useRef(resolved)
  const ctlRef = useRef<TermControl | null>(null)
  const modeRef = useRef<SizeMode>('fit')

  const sizeTitleId = useId()
  const sizeDialogRef = useRef<HTMLDialogElement>(null)
  const colsFieldRef = useRef<HTMLInputElement>(null)

  const [status, setStatus] = useState<Status>('connecting')
  const [dims, setDims] = useState({ cols: 120, rows: 40 })
  const [sizeMode, setSizeMode] = useState<SizeMode>('fit')
  const [sizeOpen, setSizeOpen] = useState(false)
  const [draftCols, setDraftCols] = useState('120')
  const [draftRows, setDraftRows] = useState('40')

  useEffect(() => {
    resolvedThemeRef.current = resolved
    if (termRef.current) {
      termRef.current.options.theme = XTERM_THEMES[resolved]
    }
  }, [resolved])

  useEffect(() => {
    const dialog = sizeDialogRef.current
    if (!dialog) return
    dialog.setAttribute('closedby', 'any')
    if ('closedBy' in HTMLDialogElement.prototype) return

    const outside = (event: PointerEvent) => {
      const rect = dialog.getBoundingClientRect()
      return (
        event.clientX < rect.left ||
        event.clientX > rect.right ||
        event.clientY < rect.top ||
        event.clientY > rect.bottom
      )
    }
    let pressedOutside = false
    const onPointerDown = (event: PointerEvent) => {
      pressedOutside = outside(event)
    }
    const onPointerUp = (event: PointerEvent) => {
      if (pressedOutside && outside(event)) dialog.close()
      pressedOutside = false
    }
    dialog.addEventListener('pointerdown', onPointerDown)
    dialog.addEventListener('pointerup', onPointerUp)
    return () => {
      dialog.removeEventListener('pointerdown', onPointerDown)
      dialog.removeEventListener('pointerup', onPointerUp)
    }
  }, [])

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

    // Last accepted fit. Compared so a 1px layout nudge cannot flip a single row.
    let fitted: FitSample | null = null

    const measureFitDims = (): FitSample | null => {
      const cell = readCellSize(term)
      const frame = host.parentElement
      if (!cell || !frame) return null
      const box = contentBox(viewport)
      const frameChrome = chrome(frame)
      const termChrome = term.element ? chrome(term.element) : { x: 0, y: 0 }
      // xterm reserves a vertical scrollbar inside the widget when scrollback > 0.
      // Leave that width out so the frame cannot grow a page scrollbar and lose a row.
      const scrollW = term.options.scrollback === 0 ? 0 : (term.options.overviewRuler?.width ?? 14)
      const availW = box.width - frameChrome.x - termChrome.x - scrollW
      const availH = box.height - frameChrome.y - termChrome.y
      if (availW <= 0 || availH <= 0) return null
      return {
        cols: clamp(Math.floor(availW / cell.width), MIN_COLS, MAX_COLS),
        rows: clamp(Math.floor(availH / cell.height), MIN_ROWS, MAX_ROWS),
        boxW: box.width,
        boxH: box.height,
        cellW: cell.width,
        cellH: cell.height,
      }
    }

    const sendResize = (cols: number, rows: number, force = false) => {
      if (!force && cols === lastCols && rows === lastRows) return
      lastCols = cols
      lastRows = rows
      if (term.cols !== cols || term.rows !== rows) {
        term.resize(cols, rows)
      }
      setDims((prev) => (prev.cols === cols && prev.rows === rows ? prev : { cols, rows }))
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
      if (!force && fitted && isBoundaryFlicker(fitted, proposed)) return
      fitted = proposed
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
    // Web fonts can change the cell metric after the first fit. Refit once they settle.
    void document.fonts.ready.then(() => {
      if (!disposed && modeRef.current === 'fit') fitToViewport(false)
    })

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
  }, [sessionId])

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

  const openSizeDialog = () => {
    setDraftCols(String(dims.cols))
    setDraftRows(String(dims.rows))
    const dialog = sizeDialogRef.current
    if (dialog && !dialog.open) dialog.showModal()
    setSizeOpen(true)
    requestAnimationFrame(() => colsFieldRef.current?.focus())
  }

  const closeSizeDialog = () => {
    const dialog = sizeDialogRef.current
    if (dialog?.open) dialog.close()
    setSizeOpen(false)
  }

  const handleApplyDims = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    if (!e.currentTarget.reportValidity()) return
    const c = Number(draftCols)
    const r = Number(draftRows)
    if (!Number.isFinite(c) || !Number.isFinite(r)) return
    modeRef.current = 'fixed'
    setSizeMode('fixed')
    ctlRef.current?.applySize(c, r, true)
    closeSizeDialog()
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
            <div className="mc-seg" role="radiogroup" aria-label="Terminal sizing mode">
              <button
                type="button"
                role="radio"
                aria-checked={sizeMode === 'fit'}
                onClick={handleFitClick}
                data-testid="size-fit"
                className="mc-seg-item"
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
                    role="radio"
                    aria-checked={active}
                    onClick={() => handlePresetClick(p.cols, p.rows)}
                    data-testid={`size-preset-${p.cols}x${p.rows}`}
                    className="mc-seg-item mc-tabular"
                  >
                    {p.label}
                  </button>
                )
              })}
            </div>

            <button
              type="button"
              onClick={openSizeDialog}
              data-testid="term-dims"
              className="mc-btn mc-btn-compact mc-mono mc-tabular min-w-[14ch] justify-center whitespace-nowrap"
              aria-haspopup="dialog"
              aria-expanded={sizeOpen}
              title="Current terminal size. Click to set columns and rows."
            >
              {dims.cols} × {dims.rows}
            </button>

            <button
              type="button"
              onClick={() => setNetworkOpen(true)}
              className="mc-btn mc-btn-compact mc-mono"
              style={
                sessionNetwork
                  ? { color: networkModeTone(sessionNetwork.network_mode) }
                  : undefined
              }
              title="Inspect or configure session network policy"
            >
              Net:{' '}
              {sessionNetwork ? formatNetworkModeLabel(sessionNetwork.network_mode) : '…'}
            </button>

            <Link
              to={`/replay/${sessionId}`}
              className="mc-btn mc-btn-compact"
              title="Open asciinema replay and GIF export"
            >
              <span className="mc-bracket-glyph" aria-hidden="true">
                [
              </span>
              Replay
              <span className="mc-bracket-glyph" aria-hidden="true">
                ]
              </span>
            </Link>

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

            <ThemeToggle compact />
          </div>
        </div>
      </header>

      <div
        ref={viewportRef}
        className={`mc-scroll-pane flex min-h-0 flex-1 items-center justify-center p-3 ${
          sizeMode === 'fit' ? 'overflow-hidden' : 'overflow-auto'
        }`}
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

      <dialog
        ref={sizeDialogRef}
        className="mc-dialog mc-dialog-compact"
        aria-labelledby={sizeTitleId}
        onClose={() => setSizeOpen(false)}
      >
        <form onSubmit={handleApplyDims} className="flex flex-col gap-4 p-5">
          <div>
            <h1
              id={sizeTitleId}
              className="mc-mono m-0 text-xs font-medium tracking-wider text-[var(--text-2)] uppercase"
            >
              Terminal size
            </h1>
            <p className="mt-2 text-sm text-[var(--text-2)]">
              Current grid{' '}
              <span className="mc-mono mc-tabular text-[var(--text)]">
                {dims.cols} × {dims.rows}
              </span>
            </p>
          </div>

          <div className="grid gap-3 sm:grid-cols-2">
            <label
              className="flex flex-col gap-1.5 text-xs text-[var(--text-2)]"
              data-error={`Enter a column count from ${MIN_COLS} to ${MAX_COLS}.`}
            >
              <span className="mc-mono tracking-wider uppercase">Columns</span>
              <input
                ref={colsFieldRef}
                type="number"
                required
                min={MIN_COLS}
                max={MAX_COLS}
                inputMode="numeric"
                value={draftCols}
                onChange={(e) => setDraftCols(e.target.value)}
                aria-label="Terminal columns"
                data-testid="input-cols"
                className="mc-input mc-mono mc-tabular w-full text-base"
              />
            </label>
            <label
              className="flex flex-col gap-1.5 text-xs text-[var(--text-2)]"
              data-error={`Enter a row count from ${MIN_ROWS} to ${MAX_ROWS}.`}
            >
              <span className="mc-mono tracking-wider uppercase">Rows</span>
              <input
                type="number"
                required
                min={MIN_ROWS}
                max={MAX_ROWS}
                inputMode="numeric"
                value={draftRows}
                onChange={(e) => setDraftRows(e.target.value)}
                aria-label="Terminal rows"
                data-testid="input-rows"
                className="mc-input mc-mono mc-tabular w-full text-base"
              />
            </label>
          </div>

          <div className="flex justify-end gap-2">
            <button type="button" className="mc-btn" onClick={closeSizeDialog}>
              Cancel
            </button>
            <button type="submit" className="mc-btn mc-btn-primary" data-testid="apply-dims">
              Apply
            </button>
          </div>
        </form>
      </dialog>
      <SessionNetworkModal
        sessionId={networkOpen ? sessionId : null}
        onClose={() => setNetworkOpen(false)}
      />
    </div>
  )
}
