import { useMutation, useQuery } from '@tanstack/react-query'
import * as AsciinemaPlayer from 'asciinema-player'
import 'asciinema-player/dist/bundle/asciinema-player.css'
import type { FormEvent } from 'react'
import { useEffect, useId, useRef, useState } from 'react'
import { Link, useParams } from 'react-router'
import { ThemeToggle } from '../components/BlueprintPrimitives.tsx'
import {
  exportRecordingGif,
  fetchRecordingCast,
  getGatewayInfo,
  getRecording,
  type GifExportRequest,
  type RecordingStatus,
} from '../lib/api.ts'
import { useTheme } from '../lib/theme.ts'

function formatDuration(ms: number): string {
  const totalSec = Math.floor(ms / 1000)
  const mins = Math.floor(totalSec / 60)
  const secs = totalSec % 60
  return mins > 0 ? `${mins}m ${String(secs).padStart(2, '0')}s` : `${secs}s`
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`
}

function statusVisual(status: RecordingStatus): { color: string; symbol: string } {
  switch (status) {
    case 'recording':
      return { color: 'var(--warn)', symbol: '●' }
    case 'completed':
      return { color: 'var(--allow)', symbol: '✓' }
    case 'truncated':
      return { color: 'var(--warn)', symbol: '▲' }
    case 'failed':
      return { color: 'var(--deny)', symbol: '×' }
  }
}

function triggerDownload(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = filename
  document.body.appendChild(a)
  a.click()
  a.remove()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

interface PlayerInstance {
  dispose: () => void
}

/**
 * Adaptive-canvas asciicast v2 replay page.
 * Locks player grid to the recording's peak `max_cols × max_rows` so mid-session
 * window resizes never cause outer-frame layout jitter.
 */
export function SessionReplay() {
  const { sessionId = '' } = useParams()
  const { resolved } = useTheme()
  const playerHostRef = useRef<HTMLDivElement>(null)
  const gifDialogRef = useRef<HTMLDialogElement>(null)
  const gifTitleId = useId()

  const [gifOpen, setGifOpen] = useState(false)
  const [clearOnShrink, setClearOnShrink] = useState(true)
  const [idleLimit, setIdleLimit] = useState('2.0')
  const [speed, setSpeed] = useState('1.0')
  const [fontFamily, setFontFamily] = useState('')

  const { data: info } = useQuery({
    queryKey: ['gateway-info'],
    queryFn: ({ signal }) => getGatewayInfo(signal),
    staleTime: 60_000,
    retry: false,
  })
  const gifAvailable = info?.gif_export_available ?? false

  const {
    data: meta,
    error: metaErr,
    isPending: metaPending,
    refetch: refetchMeta,
  } = useQuery({
    queryKey: ['recording', sessionId],
    queryFn: ({ signal }) => getRecording(sessionId, signal),
    enabled: sessionId.length > 0,
  })

  const {
    data: castText,
    error: castErr,
    isPending: castPending,
    refetch: refetchCast,
  } = useQuery({
    queryKey: ['recording-cast', sessionId],
    queryFn: ({ signal }) => fetchRecordingCast(sessionId, signal),
    enabled: sessionId.length > 0,
  })

  const gifMut = useMutation({
    mutationFn: (req: GifExportRequest) => exportRecordingGif(sessionId, req),
    onSuccess: ({ blob }) => {
      triggerDownload(blob, `zelcage-${sessionId.slice(0, 12)}.gif`)
      gifDialogRef.current?.close()
    },
  })

  useEffect(() => {
    const host = playerHostRef.current
    if (!host || !castText || !meta) return
    host.innerHTML = ''
    const createFn = AsciinemaPlayer.create as unknown as (
      src: { data: string },
      el: HTMLElement,
      opts: Record<string, unknown>,
    ) => PlayerInstance
    const player = createFn({ data: castText }, host, {
      cols: meta.max_cols,
      rows: meta.max_rows,
      fit: 'both',
      idleTimeLimit: 2,
      preload: true,
      theme: resolved === 'dark' ? 'asciinema' : 'solarized-light',
      terminalFontFamily:
        "'JetBrainsMono Nerd Font', 'FiraCode Nerd Font', 'MesloLGS NF', 'JetBrains Mono', monospace",
    })
    return () => {
      player.dispose()
      host.innerHTML = ''
    }
  }, [castText, meta, resolved])

  const openGifDialog = () => {
    const dialog = gifDialogRef.current
    if (!dialog) return
    gifMut.reset()
    setGifOpen(true)
    if (!dialog.open) dialog.showModal()
  }

  const handleGifSubmit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    const parsedIdle = Number(idleLimit)
    const parsedSpeed = Number(speed)
    const req: GifExportRequest = {
      clear_on_shrink: clearOnShrink,
      ...(Number.isFinite(parsedIdle) ? { idle_time_limit: parsedIdle } : {}),
      ...(Number.isFinite(parsedSpeed) ? { speed: parsedSpeed } : {}),
      ...(fontFamily.trim() ? { font_family: fontFamily.trim() } : {}),
    }
    gifMut.mutate(req)
  }

  const handleDownloadCast = () => {
    if (!castText) return
    const blob = new Blob([castText], { type: 'application/x-asciicast;charset=utf-8' })
    triggerDownload(blob, `zelcage-${sessionId.slice(0, 12)}.cast`)
  }

  const visual = meta ? statusVisual(meta.status) : null

  return (
    <div className="flex h-full flex-col bg-[var(--bg)] text-[var(--text)]">
      <header className="mc-header shrink-0">
        <div className="flex flex-wrap items-center gap-3 px-4 py-2 text-xs">
          <Link
            to="/"
            className="mc-mono text-[var(--text-2)] transition-colors hover:text-[var(--accent)]"
          >
            ← Sessions
          </Link>
          <span className="text-[var(--border-strong)]" aria-hidden="true">
            /
          </span>
          <span className="mc-mono truncate font-medium text-[var(--text)]">
            {meta?.name ? `${meta.name} (${sessionId.slice(0, 8)})` : sessionId.slice(0, 12)}
          </span>

          {meta && visual ? (
            <>
              <span
                className="mc-mono inline-flex items-center gap-1.5 border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5"
                style={{ color: visual.color }}
              >
                <span aria-hidden="true">{visual.symbol}</span>
                {meta.status}
              </span>
              <span
                className="mc-mono mc-tabular hidden border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5 text-[var(--text-2)] sm:inline-flex"
                title="Peak canvas dimensions locked to prevent resize clipping"
              >
                MAX {meta.max_cols}×{meta.max_rows}
              </span>
              <span className="mc-mono mc-tabular hidden text-[var(--text-3)] md:inline">
                {formatDuration(meta.duration_ms)} · {formatBytes(meta.size_bytes)}
              </span>
            </>
          ) : null}

          <div className="ml-auto flex flex-wrap items-center gap-2">
            {meta?.status === 'recording' ? (
              <Link to={`/session/${sessionId}`} className="mc-btn mc-btn-compact">
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                Live Terminal
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </Link>
            ) : null}

            <button
              type="button"
              onClick={() => {
                void refetchMeta()
                void refetchCast()
              }}
              className="mc-btn mc-btn-compact"
              title="Reload latest recording frames"
            >
              ↻
            </button>

            <button
              type="button"
              disabled={!castText}
              onClick={handleDownloadCast}
              className="mc-btn mc-btn-compact"
            >
              <span className="mc-bracket-glyph" aria-hidden="true">
                [
              </span>
              .cast
              <span className="mc-bracket-glyph" aria-hidden="true">
                ]
              </span>
            </button>

            <button
              type="button"
              disabled={!gifAvailable || !meta}
              onClick={openGifDialog}
              className="mc-btn mc-btn-primary mc-btn-compact"
              aria-haspopup="dialog"
              aria-expanded={gifOpen}
              title={
                gifAvailable
                  ? 'Export fixed-canvas GIF via agg'
                  : 'Install `agg` on the gateway host to enable GIF export'
              }
            >
              <span className="mc-bracket-glyph" aria-hidden="true">
                [
              </span>
              Export GIF
              <span className="mc-bracket-glyph" aria-hidden="true">
                ]
              </span>
            </button>

            <ThemeToggle compact />
          </div>
        </div>
      </header>

      <div className="mc-scroll-pane flex min-h-0 flex-1 items-center justify-center overflow-auto p-4">
        {metaPending || castPending ? (
          <p className="mc-mono text-xs text-[var(--text-3)]">Loading recording…</p>
        ) : metaErr || castErr ? (
          <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
            [ERR] {(metaErr ?? castErr)?.message}
          </p>
        ) : (
          <div className="mc-frame mc-frame-static flex h-full w-full max-w-6xl flex-col p-3">
            <span className="mc-corner mc-corner-tl" aria-hidden="true" />
            <span className="mc-corner mc-corner-tr" aria-hidden="true" />
            <span className="mc-corner mc-corner-br" aria-hidden="true" />
            <span className="mc-corner mc-corner-bl" aria-hidden="true" />
            <div ref={playerHostRef} className="min-h-0 flex-1 overflow-hidden" />
          </div>
        )}
      </div>

      <dialog
        ref={gifDialogRef}
        className="mc-dialog mc-dialog-compact"
        aria-labelledby={gifTitleId}
        onClose={() => setGifOpen(false)}
      >
        <div className="mc-dialog-head">
          <div className="min-w-0">
            <p className="mc-mono text-[10px] tracking-widest text-[var(--text-3)] uppercase">
              AGG // FIXED MAX CANVAS
            </p>
            <h2 id={gifTitleId} className="text-sm font-medium text-[var(--text)]">
              Export GIF ({meta?.max_cols ?? 120}×{meta?.max_rows ?? 40})
            </h2>
          </div>
          <button
            type="button"
            onClick={() => gifDialogRef.current?.close()}
            className="mc-btn mc-btn-compact"
            aria-label="Close GIF export dialog"
          >
            ×
          </button>
        </div>

        <form onSubmit={handleGifSubmit} className="space-y-4 p-4 text-xs">
          <div className="grid grid-cols-2 gap-3">
            <label className="flex flex-col gap-1 text-[var(--text-2)]">
              <span className="mc-mono text-[11px] uppercase">Idle Limit (s)</span>
              <input
                type="number"
                step="0.1"
                min={0.1}
                max={60}
                value={idleLimit}
                onChange={(e) => setIdleLimit(e.target.value)}
                className="mc-input mc-mono mc-tabular w-full"
              />
            </label>
            <label className="flex flex-col gap-1 text-[var(--text-2)]">
              <span className="mc-mono text-[11px] uppercase">Speed (×)</span>
              <input
                type="number"
                step="0.25"
                min={0.25}
                max={4}
                value={speed}
                onChange={(e) => setSpeed(e.target.value)}
                className="mc-input mc-mono mc-tabular w-full"
              />
            </label>
          </div>

          <label className="flex flex-col gap-1 text-[var(--text-2)]">
            <span className="mc-mono text-[11px] uppercase">Nerd Font Family (optional)</span>
            <input
              type="text"
              placeholder="Gateway default (JetBrainsMono Nerd Font, ...)"
              value={fontFamily}
              onChange={(e) => setFontFamily(e.target.value)}
              className="mc-input w-full"
            />
          </label>

          <label className="inline-flex cursor-pointer items-center gap-2 text-[var(--text-2)] select-none">
            <input
              type="checkbox"
              checked={clearOnShrink}
              onChange={(e) => setClearOnShrink(e.target.checked)}
              className="h-4 w-4 accent-[var(--accent)]"
            />
            <span className="mc-mono">Inject clear-screen on window shrink (mitigate artifacts)</span>
          </label>

          {gifMut.error ? (
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {gifMut.error.message}
            </p>
          ) : null}

          <div className="flex justify-end gap-2 pt-1">
            <button
              type="button"
              onClick={() => gifDialogRef.current?.close()}
              className="mc-btn mc-btn-compact"
            >
              Cancel
            </button>
            <button
              type="submit"
              disabled={gifMut.isPending}
              className="mc-btn mc-btn-primary mc-btn-compact"
            >
              <span className="mc-bracket-glyph" aria-hidden="true">
                [
              </span>
              {gifMut.isPending ? 'Rendering…' : 'Render GIF'}
              <span className="mc-bracket-glyph" aria-hidden="true">
                ]
              </span>
            </button>
          </div>
        </form>
      </dialog>
    </div>
  )
}
