import { useMutation, useQuery } from '@tanstack/react-query'
import * as AsciinemaPlayer from 'asciinema-player'
import 'asciinema-player/dist/bundle/asciinema-player.css'
import type { ChangeEvent, CSSProperties, DragEvent, FormEvent } from 'react'
import { useEffect, useId, useMemo, useRef, useState } from 'react'
import { Link, useMatch, useNavigate, useParams } from 'react-router'
import { Checkbox, StableLabel, ThemeToggle } from '../components/BlueprintPrimitives.tsx'
import {
  exportRecordingGif,
  fetchRecordingCast,
  formatBytes,
  formatDuration,
  getGatewayInfo,
  getRecording,
  type GifExportRequest,
  type RecordingStatus,
} from '../lib/api.ts'
import {
  DEFAULT_IDLE_TIME_LIMIT_SEC,
  getLocalCast,
  parseCastMetadata,
  readAndStoreCastFile,
  useLocalCasts,
  type CastMarker,
  type CastMarkerSource,
} from '../lib/localCast.ts'
import { useTheme } from '../lib/theme.ts'

const COPY_LABELS = ['Copy', 'Copied'] as const
const TERMINAL_FONT_FAMILY =
  "'JetBrainsMono Nerd Font', 'FiraCode Nerd Font', 'MesloLGS NF', 'JetBrains Mono', monospace"

function measureTerminalCharWidth(): number {
  if (typeof document === 'undefined') return 9
  const canvas = document.createElement('canvas')
  const ctx = canvas.getContext('2d')
  if (!ctx) return 9
  ctx.font = `15px ${TERMINAL_FONT_FAMILY}`
  const width = ctx.measureText('0').width
  return Number.isFinite(width) && width > 4 ? width : 9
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

function sourceTone(source: CastMarkerSource): string {
  switch (source) {
    case 'mcp':
      return 'var(--accent)'
    case 'shell':
      return 'var(--allow)'
    case 'marker':
      return 'var(--idle)'
  }
}

function formatMarkerTime(seconds: number): string {
  const total = Math.max(0, Math.floor(seconds))
  const mins = Math.floor(total / 60)
  const secs = total % 60
  return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`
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
  seek: (where: number | { marker: number }) => Promise<void> | void
  getCurrentTime: () => Promise<number | undefined> | number | undefined
  addEventListener: (name: string, callback: () => void) => void
  dispose: () => void
}

/**
 * Adaptive-canvas asciicast v2/v3 replay page.
 * Anchors the outer frame to the recording's peak `maxCols × maxRows` canvas
 * inside the available stage so internal PTY resizes scale smoothly from the
 * center without shifting or clipping the player controls.
 */
export function SessionReplay() {
  const { sessionId = '', localId } = useParams()
  const isLocalRoute = useMatch('/replay/local/*') !== null || sessionId.length === 0
  const navigate = useNavigate()
  const { resolved } = useTheme()

  const stageRef = useRef<HTMLDivElement>(null)
  const playerHostRef = useRef<HTMLDivElement>(null)
  const playerRef = useRef<PlayerInstance | null>(null)
  const gifDialogRef = useRef<HTMLDialogElement>(null)
  const uploadInputRef = useRef<HTMLInputElement>(null)
  const gifTitleId = useId()

  const [gifOpen, setGifOpen] = useState(false)
  const [clearOnShrink, setClearOnShrink] = useState(true)
  const [idleLimit, setIdleLimit] = useState('2.0')
  const [speed, setSpeed] = useState('1.0')
  const [fontFamily, setFontFamily] = useState('')
  const [uploadErr, setUploadErr] = useState<string | null>(null)
  const [dragging, setDragging] = useState(false)

  const [sidebarOpen, setSidebarOpen] = useState(() =>
    typeof window !== 'undefined' ? window.innerWidth >= 1024 : true,
  )
  const [sourceFilter, setSourceFilter] = useState<'all' | 'mcp' | 'shell'>('all')
  const [expandedMarker, setExpandedMarker] = useState<number | null>(null)
  const [copiedMarker, setCopiedMarker] = useState<number | null>(null)
  const [currentTimeSec, setCurrentTimeSec] = useState(0)
  const [stageSize, setStageSize] = useState<{ width: number; height: number } | null>(null)
  const [charW, setCharW] = useState<number>(() => measureTerminalCharWidth())

  useLocalCasts()
  const localEntry = isLocalRoute ? getLocalCast(localId) : null

  const { data: info } = useQuery({
    queryKey: ['gateway-info'],
    queryFn: ({ signal }) => getGatewayInfo(signal),
    staleTime: 60_000,
    retry: false,
    enabled: !isLocalRoute,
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
    enabled: !isLocalRoute && sessionId.length > 0,
  })

  const {
    data: remoteCastText,
    error: castErr,
    isPending: castPending,
    refetch: refetchCast,
  } = useQuery({
    queryKey: ['recording-cast', sessionId],
    queryFn: ({ signal }) => fetchRecordingCast(sessionId, signal),
    enabled: !isLocalRoute && sessionId.length > 0,
  })

  const gifMut = useMutation({
    mutationFn: (req: GifExportRequest) => exportRecordingGif(sessionId, req),
    onSuccess: ({ blob }) => {
      triggerDownload(blob, `zelcage-${sessionId.slice(0, 12)}.gif`)
      gifDialogRef.current?.close()
    },
  })

  const activeCastText = isLocalRoute ? (localEntry?.castText ?? null) : (remoteCastText ?? null)

  const parsedCast = useMemo(
    () => (activeCastText ? parseCastMetadata(activeCastText, DEFAULT_IDLE_TIME_LIMIT_SEC) : null),
    [activeCastText],
  )

  const activeCols =
    Math.max(
      isLocalRoute ? (localEntry?.maxCols ?? 0) : (meta?.max_cols ?? 0),
      parsedCast?.maxCols ?? 0,
    ) || null
  const activeRows =
    Math.max(
      isLocalRoute ? (localEntry?.maxRows ?? 0) : (meta?.max_rows ?? 0),
      parsedCast?.maxRows ?? 0,
    ) || null
  const activeDurationMs = isLocalRoute
    ? (localEntry?.durationMs ?? parsedCast?.durationMs ?? null)
    : Math.max(meta?.duration_ms ?? 0, parsedCast?.durationMs ?? 0)
  const activeSizeBytes = isLocalRoute
    ? (localEntry?.sizeBytes ?? null)
    : (meta?.size_bytes ?? null)

  const markers: readonly CastMarker[] = useMemo(() => parsedCast?.markers ?? [], [parsedCast])
  const hasMcp = useMemo(() => markers.some((m) => m.source === 'mcp'), [markers])
  const hasShell = useMemo(() => markers.some((m) => m.source === 'shell'), [markers])

  const filteredMarkers = useMemo(() => {
    if (sourceFilter === 'all') return markers
    return markers.filter((m) => m.source === sourceFilter)
  }, [markers, sourceFilter])

  const activeMarkerIndex = useMemo(() => {
    let active: number | null = null
    for (const m of filteredMarkers) {
      if (m.timeSec <= currentTimeSec + 0.05) {
        active = m.index
      } else {
        break
      }
    }
    return active
  }, [filteredMarkers, currentTimeSec])

  const [prevCast, setPrevCast] = useState<string | null>(activeCastText)
  if (activeCastText !== prevCast) {
    setPrevCast(activeCastText)
    setExpandedMarker(null)
    setCopiedMarker(null)
    setCurrentTimeSec(0)
    setSourceFilter('all')
  }

  useEffect(() => {
    let cancelled = false
    if (typeof document !== 'undefined' && document.fonts?.ready) {
      void document.fonts.ready.then(() => {
        if (!cancelled) setCharW(measureTerminalCharWidth())
      })
    }
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    const stage = stageRef.current
    if (!stage) return
    const measureStage = () => {
      const rect = stage.getBoundingClientRect()
      const w = Math.floor(rect.width)
      const h = Math.floor(rect.height)
      if (w <= 0 || h <= 0) return
      setStageSize((prev) =>
        prev && prev.width === w && prev.height === h ? prev : { width: w, height: h },
      )
    }
    measureStage()
    const ro = new ResizeObserver(() => measureStage())
    ro.observe(stage)
    return () => ro.disconnect()
  }, [activeCastText, sidebarOpen])

  useEffect(() => {
    const host = playerHostRef.current
    if (!host || !activeCastText || !activeCols || !activeRows) return
    host.innerHTML = ''
    const createFn = AsciinemaPlayer.create as unknown as (
      src: { data: string },
      el: HTMLElement,
      opts: Record<string, unknown>,
    ) => PlayerInstance
    const player = createFn({ data: activeCastText }, host, {
      cols: activeCols,
      rows: activeRows,
      fit: 'both',
      idleTimeLimit: DEFAULT_IDLE_TIME_LIMIT_SEC,
      preload: true,
      theme: resolved === 'dark' ? 'asciinema' : 'solarized-light',
      terminalFontFamily: TERMINAL_FONT_FAMILY,
    })
    playerRef.current = player

    let disposed = false
    const syncTime = () => {
      if (disposed) return
      void Promise.resolve(player.getCurrentTime())
        .then((t) => {
          if (!disposed && typeof t === 'number' && Number.isFinite(t)) {
            setCurrentTimeSec((prev) => (Math.abs(prev - t) < 0.05 ? prev : t))
          }
        })
        .catch(() => undefined)
    }

    for (const ev of ['seeked', 'play', 'playing', 'pause', 'ended']) {
      player.addEventListener(ev, syncTime)
    }
    const timeTimer = window.setInterval(syncTime, 250)

    return () => {
      disposed = true
      playerRef.current = null
      window.clearInterval(timeTimer)
      player.dispose()
      host.innerHTML = ''
    }
  }, [activeCastText, activeCols, activeRows, resolved])

  const anchorStyle: CSSProperties | undefined = useMemo(() => {
    if (!stageSize || !activeCols || !activeRows) return undefined
    const frameChrome = 18 // 8px padding * 2 + 1px border * 2
    const controlBarH = 32
    const charH = 20 // 15px * 4/3 line-height
    const padW = 2.5 * charW
    const padH = (7 / 6) * charH

    const availW = Math.max(160, stageSize.width - frameChrome)
    const availH = Math.max(160, stageSize.height - frameChrome)
    const peakTermW = activeCols * charW + padW
    const peakTermH = activeRows * charH + padH
    const scale = Math.min(availW / peakTermW, Math.max(0.05, (availH - controlBarH) / peakTermH))
    const innerW = Math.max(160, Math.floor(peakTermW * scale))
    const innerH = Math.max(120, Math.floor(peakTermH * scale + controlBarH))

    return {
      width: `${innerW + frameChrome}px`,
      height: `${innerH + frameChrome}px`,
    }
  }, [stageSize, activeCols, activeRows, charW])

  const handleCastFile = async (file: File) => {
    setUploadErr(null)
    try {
      const entry = await readAndStoreCastFile(file)
      void navigate(`/replay/local/${encodeURIComponent(entry.id)}`)
    } catch (err) {
      setUploadErr(err instanceof Error ? err.message : 'Failed to parse .cast file.')
    }
  }

  const handleFileChange = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (file) void handleCastFile(file)
  }

  const handleDragOver = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.types.includes('Files')) return
    e.preventDefault()
    if (!dragging) setDragging(true)
  }

  const handleDragLeave = (e: DragEvent<HTMLDivElement>) => {
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
      setDragging(false)
    }
  }

  const handleDrop = (e: DragEvent<HTMLDivElement>) => {
    e.preventDefault()
    setDragging(false)
    const file = e.dataTransfer.files[0]
    if (file) void handleCastFile(file)
  }

  const seekToMarker = (marker: CastMarker) => {
    const player = playerRef.current
    if (!player) return
    setCurrentTimeSec(marker.timeSec)
    void Promise.resolve(player.seek({ marker: marker.markerIndex })).catch(() => {
      void Promise.resolve(player.seek(marker.timeSec)).catch(() => undefined)
    })
  }

  const handleOperationClick = (marker: CastMarker) => {
    seekToMarker(marker)
    setExpandedMarker((prev) => (prev === marker.index ? null : marker.index))
  }

  const handleCopyDetail = (marker: CastMarker) => {
    if (!navigator.clipboard) return
    void navigator.clipboard.writeText(marker.detail).then(() => {
      setCopiedMarker(marker.index)
      window.setTimeout(() => {
        setCopiedMarker((prev) => (prev === marker.index ? null : prev))
      }, 1500)
    })
  }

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
    if (!activeCastText) return
    const blob = new Blob([activeCastText], { type: 'application/x-asciicast;charset=utf-8' })
    const filename = isLocalRoute
      ? localEntry?.name.endsWith('.cast')
        ? localEntry.name
        : `${localEntry?.name ?? 'local-recording'}.cast`
      : `zelcage-${sessionId.slice(0, 12)}.cast`
    triggerDownload(blob, filename)
  }

  const visual = !isLocalRoute && meta ? statusVisual(meta.status) : null
  const headerTitle = isLocalRoute
    ? (localEntry?.title ?? localEntry?.name ?? 'Local .cast replay')
    : meta?.name
      ? `${meta.name} (${sessionId.slice(0, 8)})`
      : sessionId.slice(0, 12)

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
          <span className="mc-mono max-w-[18rem] truncate font-medium text-[var(--text)]">
            {headerTitle}
          </span>

          {isLocalRoute && localEntry ? (
            <span
              className="mc-mono inline-flex items-center gap-1.5 border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5"
              style={{ color: 'var(--idle)' }}
            >
              <span aria-hidden="true">◇</span>
              local · v{localEntry.version}
            </span>
          ) : meta && visual ? (
            <span
              className="mc-mono inline-flex items-center gap-1.5 border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5"
              style={{ color: visual.color }}
            >
              <span aria-hidden="true">{visual.symbol}</span>
              {meta.status}
            </span>
          ) : null}

          {activeCols && activeRows ? (
            <span
              className="mc-mono mc-tabular hidden border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5 text-[var(--text-2)] sm:inline-flex"
              title="Peak canvas dimensions locked to prevent resize clipping"
            >
              MAX {activeCols}×{activeRows}
            </span>
          ) : null}

          {activeDurationMs !== null && activeSizeBytes !== null ? (
            <span className="mc-mono mc-tabular hidden text-[var(--text-3)] md:inline">
              {formatDuration(activeDurationMs)} · {formatBytes(activeSizeBytes)}
            </span>
          ) : null}

          <div className="ml-auto flex flex-wrap items-center gap-2">
            <input
              ref={uploadInputRef}
              type="file"
              accept=".cast,.txt,application/x-asciicast,application/json"
              onChange={handleFileChange}
              className="hidden"
              aria-label="Upload .cast file for replay"
            />

            {activeCastText ? (
              <button
                type="button"
                onClick={() => setSidebarOpen((open) => !open)}
                className="mc-btn mc-btn-compact"
                aria-expanded={sidebarOpen}
                data-testid="toggle-ops-sidebar"
                title="Toggle operations timeline sidebar"
              >
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                <span className="mc-tabular">Ops ({markers.length})</span>
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
            ) : null}

            <button
              type="button"
              onClick={() => uploadInputRef.current?.click()}
              className="mc-btn mc-btn-compact"
              data-testid="replay-upload-cast"
              title="Load a local asciicast (.cast) file for replay"
            >
              <span className="mc-bracket-glyph" aria-hidden="true">
                [
              </span>
              Upload .cast
              <span className="mc-bracket-glyph" aria-hidden="true">
                ]
              </span>
            </button>

            {!isLocalRoute && meta?.status === 'recording' ? (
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

            {!isLocalRoute ? (
              <button
                type="button"
                onClick={() => {
                  void refetchMeta()
                  void refetchCast()
                }}
                className="mc-btn mc-btn-compact"
                title="Reload latest recording frames"
                aria-label="Reload latest recording frames"
              >
                ↻
              </button>
            ) : null}

            <button
              type="button"
              disabled={!activeCastText}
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

            {!isLocalRoute ? (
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
            ) : null}

            <ThemeToggle compact />
          </div>
        </div>
      </header>

      <div className="relative flex min-h-0 flex-1 overflow-hidden">
        <div
          className="flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center gap-3 overflow-hidden p-3"
          onDragOver={handleDragOver}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
        >
          {uploadErr ? (
            <p className="mc-mono shrink-0 text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {uploadErr}
            </p>
          ) : null}

          {isLocalRoute && !localEntry ? (
            <div
              className={`mc-frame mc-frame-static flex w-full max-w-lg flex-col items-center gap-4 p-8 text-center ${
                dragging ? 'bg-[var(--bg-subtle)]' : ''
              }`}
            >
              <span className="mc-corner mc-corner-tl" aria-hidden="true" />
              <span className="mc-corner mc-corner-tr" aria-hidden="true" />
              <span className="mc-corner mc-corner-br" aria-hidden="true" />
              <span className="mc-corner mc-corner-bl" aria-hidden="true" />
              <span className="mc-frame-label">LOCAL .CAST PLAYER</span>
              <div className="space-y-1.5">
                <h1 className="text-xl font-semibold text-[var(--text)]">
                  Upload an asciicast recording
                </h1>
                <p className="text-sm text-[var(--text-2)]">
                  Select or drop any asciicast v2 / v3 <code>.cast</code> file to replay it in the
                  browser without uploading to the gateway.
                </p>
              </div>
              <button
                type="button"
                onClick={() => uploadInputRef.current?.click()}
                className="mc-btn mc-btn-primary"
                data-testid="select-local-cast-btn"
              >
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                Select .cast File
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
              <p className="mc-mono text-[11px] text-[var(--text-3)]">
                {dragging ? 'Release to load recording' : 'Max 64 MiB · parsed locally in memory'}
              </p>
            </div>
          ) : !isLocalRoute && (metaPending || castPending) ? (
            <p className="mc-mono text-xs text-[var(--text-3)]">Loading recording…</p>
          ) : !isLocalRoute && (metaErr || castErr) ? (
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {(metaErr ?? castErr)?.message}
            </p>
          ) : (
            <div ref={stageRef} className="mc-replay-stage" data-testid="replay-stage">
              <div
                className={`mc-replay-anchor ${dragging ? 'bg-[var(--bg-subtle)]' : ''}`}
                style={anchorStyle}
                data-testid="replay-anchor"
              >
                <span className="mc-corner mc-corner-tl" aria-hidden="true" />
                <span className="mc-corner mc-corner-tr" aria-hidden="true" />
                <span className="mc-corner mc-corner-br" aria-hidden="true" />
                <span className="mc-corner mc-corner-bl" aria-hidden="true" />
                <div ref={playerHostRef} className="mc-replay-host" />
              </div>
            </div>
          )}
        </div>

        {activeCastText && sidebarOpen ? (
          <aside
            className="mc-replay-sidebar flex h-full shrink-0 flex-col"
            aria-label="Operations timeline"
            data-testid="replay-ops-sidebar"
          >
            <div className="flex items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-3 py-2">
              <div className="flex min-w-0 items-center gap-2">
                <span className="mc-mono text-xs font-medium tracking-wider text-[var(--text)] uppercase">
                  Operations
                </span>
                <span className="mc-mono mc-tabular text-[11px] text-[var(--text-3)]">
                  {filteredMarkers.length}
                </span>
              </div>
              <button
                type="button"
                onClick={() => setSidebarOpen(false)}
                className="mc-icon-btn"
                title="Collapse operations sidebar"
                aria-label="Collapse operations sidebar"
              >
                <svg viewBox="0 0 16 16" className="h-3.5 w-3.5" fill="none" aria-hidden="true">
                  <path
                    d="M4 4 12 12M12 4 4 12"
                    stroke="currentColor"
                    strokeWidth="1.5"
                    strokeLinecap="square"
                  />
                </svg>
              </button>
            </div>

            {hasMcp && hasShell ? (
              <div className="border-b border-[var(--border)] px-3 py-2">
                <div
                  className="mc-seg w-full"
                  role="radiogroup"
                  aria-label="Filter operations by source"
                >
                  {(['all', 'mcp', 'shell'] as const).map((kind) => (
                    <button
                      key={kind}
                      type="button"
                      role="radio"
                      aria-checked={sourceFilter === kind}
                      onClick={() => setSourceFilter(kind)}
                      className="mc-seg-item flex-1 uppercase"
                    >
                      {kind}
                    </button>
                  ))}
                </div>
              </div>
            ) : null}

            <div className="mc-scroll-pane flex-1 divide-y divide-[var(--border)] overflow-y-auto">
              {filteredMarkers.length === 0 ? (
                <p className="mc-mono px-4 py-8 text-center text-xs text-[var(--text-3)]">
                  No operation markers recorded in this .cast
                </p>
              ) : (
                filteredMarkers.map((m) => {
                  const isActive = activeMarkerIndex === m.index
                  const isExpanded = expandedMarker === m.index
                  return (
                    <div
                      key={m.index}
                      data-op-index={m.index}
                      className={`border-l-2 transition-colors ${
                        isActive
                          ? 'border-[var(--accent)] bg-[var(--bg-subtle)]'
                          : 'border-transparent'
                      }`}
                    >
                      <button
                        type="button"
                        onClick={() => handleOperationClick(m)}
                        aria-expanded={isExpanded}
                        className="flex w-full items-start gap-2 px-3 py-2 text-left transition-colors hover:bg-[var(--surface-hover)]"
                        title={`Jump to ${formatMarkerTime(m.timeSec)} and toggle command details`}
                      >
                        <span
                          className="mc-op-caret mc-mono mt-0.5 text-[11px]"
                          data-open={isExpanded ? 'true' : 'false'}
                          aria-hidden="true"
                        >
                          ▸
                        </span>
                        <div className="min-w-0 flex-1">
                          <div className="mc-mono flex items-center gap-2 text-[11px]">
                            <span className="mc-tabular text-[var(--text-3)]">
                              #{String(m.index).padStart(2, '0')}
                            </span>
                            <span className="mc-tabular font-medium text-[var(--text-2)]">
                              {formatMarkerTime(m.timeSec)}
                            </span>
                            <span
                              className="truncate font-medium"
                              style={{ color: sourceTone(m.source) }}
                            >
                              {m.tag}
                            </span>
                          </div>
                          <span className="mc-mono mt-1 block truncate text-xs text-[var(--text)]">
                            {m.summary}
                          </span>
                        </div>
                      </button>

                      {isExpanded ? (
                        <div className="border-t border-[var(--border)] bg-[var(--bg-subtle)] px-3 py-2">
                          <div className="mb-1.5 flex items-center justify-between gap-2">
                            <span className="mc-mono text-[10px] tracking-wider text-[var(--text-3)] uppercase">
                              Command Detail
                            </span>
                            <div className="flex items-center gap-1.5">
                              <button
                                type="button"
                                onClick={() => seekToMarker(m)}
                                className="mc-btn mc-btn-compact"
                              >
                                <span className="mc-bracket-glyph" aria-hidden="true">
                                  [
                                </span>
                                Jump
                                <span className="mc-bracket-glyph" aria-hidden="true">
                                  ]
                                </span>
                              </button>
                              <button
                                type="button"
                                onClick={() => handleCopyDetail(m)}
                                className="mc-btn mc-btn-compact"
                              >
                                <StableLabel
                                  active={copiedMarker === m.index ? 'Copied' : 'Copy'}
                                  options={COPY_LABELS}
                                />
                              </button>
                            </div>
                          </div>
                          <pre className="mc-mono mc-scroll-pane max-h-48 overflow-y-auto text-[11px] break-all whitespace-pre-wrap text-[var(--text)]">
                            {m.detail}
                          </pre>
                        </div>
                      ) : null}
                    </div>
                  )
                })
              )}
            </div>
          </aside>
        ) : null}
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
            <h2 id={gifTitleId} className="text-sm font-semibold text-[var(--text)]">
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

          <Checkbox
            checked={clearOnShrink}
            onChange={(e) => setClearOnShrink(e.target.checked)}
            label="Inject clear-screen on window shrink (mitigate artifacts)"
          />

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
