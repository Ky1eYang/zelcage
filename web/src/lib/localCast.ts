import { useSyncExternalStore } from 'react'

export const MAX_LOCAL_CAST_BYTES = 64 * 1024 * 1024
export const DEFAULT_IDLE_TIME_LIMIT_SEC = 2
const MAX_LOCAL_CAST_HISTORY = 5
const MAX_PARSED_MARKERS = 2000
const SUMMARY_MAX_CHARS = 72
const LEGACY_CMD_LOOKAHEAD_SEC = 1.5

export type CastMarkerSource = 'mcp' | 'shell' | 'marker'

export interface CastMarker {
  index: number
  markerIndex: number
  timeSec: number
  rawTimeSec: number
  source: CastMarkerSource
  tag: string
  summary: string
  detail: string
}

export interface CastMetadata {
  version: 2 | 3
  title: string | null
  initialCols: number
  initialRows: number
  maxCols: number
  maxRows: number
  durationMs: number
  effectiveDurationMs: number
  eventCount: number
  markers: readonly CastMarker[]
}

export interface LocalCastRecording extends CastMetadata {
  id: string
  name: string
  sizeBytes: number
  loadedAtMs: number
  castText: string
}

type Listener = () => void
const listeners = new Set<Listener>()
let history: LocalCastRecording[] = []
let seq = 0

function emit(): void {
  for (const listener of listeners) listener()
}

function subscribe(listener: Listener): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function getSnapshot(): readonly LocalCastRecording[] {
  return history
}

export function useLocalCasts(): readonly LocalCastRecording[] {
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

export function getLocalCast(id?: string): LocalCastRecording | null {
  if (!id) return history[0] ?? null
  return history.find((item) => item.id === id) ?? null
}

export function saveLocalCast(entry: LocalCastRecording): void {
  history = [entry, ...history.filter((item) => item.id !== entry.id)].slice(
    0,
    MAX_LOCAL_CAST_HISTORY,
  )
  emit()
}

export function removeLocalCast(id: string): void {
  const next = history.filter((item) => item.id !== id)
  if (next.length !== history.length) {
    history = next
    emit()
  }
}

function parseDim(raw: unknown): number | null {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return null
  const n = Math.trunc(raw)
  if (n < 1 || n > 1000) return null
  return n
}

function parseResizePayload(raw: string): { cols: number; rows: number } | null {
  const sep = raw.indexOf('x')
  if (sep <= 0 || sep >= raw.length - 1) return null
  const cols = Number(raw.slice(0, sep))
  const rows = Number(raw.slice(sep + 1))
  if (!Number.isInteger(cols) || !Number.isInteger(rows)) return null
  if (cols < 1 || cols > 1000 || rows < 1 || rows > 1000) return null
  return { cols, rows }
}

function summarizeText(raw: string): string {
  const normalized = raw.replace(/\s+/g, ' ').trim()
  if (normalized.length <= SUMMARY_MAX_CHARS) return normalized
  return `${normalized.slice(0, SUMMARY_MAX_CHARS - 1)}…`
}

/** Strips ANSI CSI/OSC/DCS/APC escapes without control-character regexes. */
function stripAnsi(raw: string): string {
  let out = ''
  const len = raw.length
  let i = 0
  while (i < len) {
    const ch = raw.charCodeAt(i)
    if (ch === 0x1b) {
      const next = i + 1 < len ? raw.charCodeAt(i + 1) : 0
      if (next === 0x5b) {
        // CSI: ESC [ ... final byte 0x40..0x7E
        i += 2
        let finalByte = 0
        while (i < len) {
          const b = raw.charCodeAt(i)
          i += 1
          if (b >= 0x40 && b <= 0x7e) {
            finalByte = b
            break
          }
        }
        // Cursor row positioning (H/f/d/E/F/J) separates visual terminal rows.
        if (
          finalByte === 0x48 ||
          finalByte === 0x66 ||
          finalByte === 0x64 ||
          finalByte === 0x45 ||
          finalByte === 0x46 ||
          finalByte === 0x4a
        ) {
          out += '\n'
        }
        continue
      }
      if (next === 0x5d || next === 0x50 || next === 0x5f) {
        // OSC (]), DCS (P), APC (_): ends at BEL (0x07) or ST (ESC \)
        i += 2
        while (i < len) {
          const b = raw.charCodeAt(i)
          if (b === 0x07) {
            i += 1
            break
          }
          if (b === 0x1b && i + 1 < len && raw.charCodeAt(i + 1) === 0x5c) {
            i += 2
            break
          }
          i += 1
        }
        continue
      }
      i += 2
      continue
    }
    out += raw[i] ?? ''
    i += 1
  }
  return out
}

function extractLegacyCommand(outputChunk: string): string | null {
  const plain = stripAnsi(outputChunk)
  const re = /(?:\[[^\]]+\]|[^\r\n]{0,40})\$[ \t]+([^\r\n]+)/g
  let lastCmd: string | null = null
  let match: RegExpExecArray | null
  while ((match = re.exec(plain)) !== null) {
    let cmd = (match[1] ?? '').trim()
    cmd = cmd.replace(/;?\s*printf\s+'[^']*__ZC_EC_[^']*'\s+\$\?\s*$/, '').trim()
    if (cmd.length > 0) lastCmd = cmd
  }
  return lastCmd
}

function classifyMarker(
  index: number,
  markerIndex: number,
  timeSec: number,
  rawTimeSec: number,
  rawLabel: string,
): { marker: CastMarker; legacyRunCommand: boolean } | null {
  const trimmed = rawLabel.trim()
  if (!trimmed) return null

  if (trimmed.startsWith('[shell]')) {
    const detail = trimmed.slice('[shell]'.length).trim() || trimmed
    return {
      legacyRunCommand: false,
      marker: {
        index,
        markerIndex,
        timeSec,
        rawTimeSec,
        source: 'shell',
        tag: 'SHELL',
        summary: summarizeText(detail),
        detail,
      },
    }
  }

  const runMatch = /^\[mcp:run_command\s+([^\]]+)\]\s*(.*)$/.exec(trimmed)
  if (runMatch) {
    const target = runMatch[1] ?? ''
    const detail = (runMatch[2] ?? '').trim() || trimmed
    return {
      legacyRunCommand: false,
      marker: {
        index,
        markerIndex,
        timeSec,
        rawTimeSec,
        source: 'mcp',
        tag: `RUN · ${target}`,
        summary: summarizeText(detail),
        detail,
      },
    }
  }

  const inputMatch = /^\[mcp:send_input\s+([^\]]+)\]\s*(.*)$/.exec(trimmed)
  if (inputMatch) {
    const target = inputMatch[1] ?? ''
    const detail = (inputMatch[2] ?? '').trim() || trimmed
    return {
      legacyRunCommand: false,
      marker: {
        index,
        markerIndex,
        timeSec,
        rawTimeSec,
        source: 'mcp',
        tag: `INPUT · ${target}`,
        summary: summarizeText(detail),
        detail,
      },
    }
  }

  const actionMatch = /^\[mcp:action:([^\]\s]+)(?:\s+([^\]]+))?\]\s*(.*)$/.exec(trimmed)
  if (actionMatch) {
    const op = actionMatch[1] ?? 'action'
    const target = actionMatch[2] ?? ''
    const extra = (actionMatch[3] ?? '').trim()
    const detail = extra || (target ? `${op} (${target})` : op)
    return {
      legacyRunCommand: false,
      marker: {
        index,
        markerIndex,
        timeSec,
        rawTimeSec,
        source: 'mcp',
        tag: target ? `ACT · ${target}` : 'ACTION',
        summary: summarizeText(detail),
        detail,
      },
    }
  }

  const legacyRun = /^mcp:run_command\s*\(pane\s+(\d+)\)$/i.exec(trimmed)
  if (legacyRun) {
    const pane = legacyRun[1] ?? '0'
    return {
      legacyRunCommand: true,
      marker: {
        index,
        markerIndex,
        timeSec,
        rawTimeSec,
        source: 'mcp',
        tag: `RUN · p${pane}`,
        summary: summarizeText(trimmed),
        detail: trimmed,
      },
    }
  }

  const legacyInput = /^mcp:send_input\s*\(pane\s+(\d+)\)$/i.exec(trimmed)
  if (legacyInput) {
    const pane = legacyInput[1] ?? '0'
    return {
      legacyRunCommand: false,
      marker: {
        index,
        markerIndex,
        timeSec,
        rawTimeSec,
        source: 'mcp',
        tag: `INPUT · p${pane}`,
        summary: summarizeText(trimmed),
        detail: trimmed,
      },
    }
  }

  const legacyAction = /^mcp:action:([^\s(]+)(?:\s*\((?:pane|tab)\s+(\d+)\))?$/i.exec(trimmed)
  if (legacyAction) {
    const op = legacyAction[1] ?? 'action'
    const num = legacyAction[2]
    return {
      legacyRunCommand: false,
      marker: {
        index,
        markerIndex,
        timeSec,
        rawTimeSec,
        source: 'mcp',
        tag: num ? `ACT · p${num}` : 'ACTION',
        summary: summarizeText(num ? `${op} (pane ${num})` : op),
        detail: trimmed,
      },
    }
  }

  if (trimmed.startsWith('mcp:')) {
    return {
      legacyRunCommand: false,
      marker: {
        index,
        markerIndex,
        timeSec,
        rawTimeSec,
        source: 'mcp',
        tag: 'MCP',
        summary: summarizeText(trimmed),
        detail: trimmed,
      },
    }
  }

  return {
    legacyRunCommand: false,
    marker: {
      index,
      markerIndex,
      timeSec,
      rawTimeSec,
      source: 'marker',
      tag: 'MARK',
      summary: summarizeText(trimmed),
      detail: trimmed,
    },
  }
}

function scanCast(
  castText: string,
  strictEvents: boolean,
  idleTimeLimitSec: number = DEFAULT_IDLE_TIME_LIMIT_SEC,
): CastMetadata {
  const len = castText.length
  let pos = 0
  let headerObj: Record<string, unknown> | null = null

  while (pos < len) {
    const nl = castText.indexOf('\n', pos)
    const end = nl === -1 ? len : nl
    const line = castText.slice(pos, end).trim()
    pos = nl === -1 ? len : nl + 1
    if (!line) continue

    let parsed: unknown
    try {
      parsed = JSON.parse(line)
    } catch {
      throw new Error('Invalid .cast header: first line must be valid JSON.')
    }
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
      throw new Error('Invalid .cast header: expected a JSON object on line 1.')
    }
    headerObj = parsed as Record<string, unknown>
    break
  }

  if (!headerObj) {
    throw new Error('The uploaded .cast file is empty.')
  }

  const rawVersion = headerObj['version']
  const version: 2 | 3 = rawVersion === 3 ? 3 : 2
  if (rawVersion !== undefined && rawVersion !== 2 && rawVersion !== 3) {
    throw new Error(`Unsupported asciicast version (${String(rawVersion)}); expected v2 or v3.`)
  }

  const term =
    typeof headerObj['term'] === 'object' && headerObj['term'] !== null
      ? (headerObj['term'] as Record<string, unknown>)
      : null

  const initialCols =
    parseDim(version === 3 ? (term?.['cols'] ?? headerObj['width']) : headerObj['width']) ?? null
  const initialRows =
    parseDim(version === 3 ? (term?.['rows'] ?? headerObj['height']) : headerObj['height']) ?? null

  if (initialCols === null || initialRows === null) {
    throw new Error('Invalid .cast header: missing valid terminal width/height dimensions.')
  }

  const title =
    typeof headerObj['title'] === 'string' && headerObj['title'].trim().length > 0
      ? headerObj['title'].trim()
      : null

  let maxCols = initialCols
  let maxRows = initialRows
  let durationSec = 0
  let prevRawSec = 0
  let idleShiftSec = 0
  let effectiveDurationSec = 0
  let eventCount = 0
  let rawMarkerOrdinal = 0
  let lineNo = 1
  const markers: CastMarker[] = []
  let pendingLegacy: { marker: CastMarker; expiresAtRawSec: number } | null = null

  while (pos < len) {
    const nl = castText.indexOf('\n', pos)
    const end = nl === -1 ? len : nl
    const line = castText.slice(pos, end).trim()
    pos = nl === -1 ? len : nl + 1
    lineNo += 1
    if (!line || (version === 3 && line.startsWith('#'))) continue

    let row: unknown
    try {
      row = JSON.parse(line)
    } catch {
      if (strictEvents) throw new Error(`Malformed JSON event on line ${lineNo}.`)
      continue
    }
    if (!Array.isArray(row) || row.length < 3) {
      if (strictEvents) throw new Error(`Invalid asciicast event tuple on line ${lineNo}.`)
      continue
    }

    const ts = row[0]
    const code = row[1]
    const payload = row[2]
    if (typeof ts !== 'number' || !Number.isFinite(ts) || ts < 0 || typeof code !== 'string') {
      if (strictEvents) throw new Error(`Invalid event timestamp or type on line ${lineNo}.`)
      continue
    }

    eventCount += 1
    const eventTimeSec = version === 3 ? durationSec + ts : ts
    if (version === 3) {
      durationSec = eventTimeSec
    } else if (ts > durationSec) {
      durationSec = ts
    }

    // Mirror asciinema-player's `timeLimiter` so marker timestamps & seek align 1:1.
    const delay = eventTimeSec - prevRawSec
    prevRawSec = eventTimeSec
    if (Number.isFinite(idleTimeLimitSec) && idleTimeLimitSec > 0 && delay > idleTimeLimitSec) {
      idleShiftSec += delay - idleTimeLimitSec
    }
    const effectiveTimeSec = Math.max(0, eventTimeSec - idleShiftSec)
    if (effectiveTimeSec > effectiveDurationSec) {
      effectiveDurationSec = effectiveTimeSec
    }

    if (code === 'r' && typeof payload === 'string') {
      const dims = parseResizePayload(payload)
      if (dims) {
        if (dims.cols > maxCols) maxCols = dims.cols
        if (dims.rows > maxRows) maxRows = dims.rows
      }
    } else if (code === 'm' && typeof payload === 'string') {
      const ordinal = rawMarkerOrdinal
      rawMarkerOrdinal += 1
      if (markers.length < MAX_PARSED_MARKERS) {
        const res = classifyMarker(
          markers.length + 1,
          ordinal,
          effectiveTimeSec,
          eventTimeSec,
          payload,
        )
        if (res) {
          markers.push(res.marker)
          pendingLegacy = res.legacyRunCommand
            ? { marker: res.marker, expiresAtRawSec: eventTimeSec + LEGACY_CMD_LOOKAHEAD_SEC }
            : null
        }
      }
    } else if (code === 'o' && typeof payload === 'string' && pendingLegacy) {
      if (eventTimeSec > pendingLegacy.expiresAtRawSec) {
        pendingLegacy = null
      } else {
        const cmd = extractLegacyCommand(payload)
        if (cmd) {
          pendingLegacy.marker.detail = cmd
          pendingLegacy.marker.summary = summarizeText(cmd)
          pendingLegacy = null
        }
      }
    }
  }

  return {
    version,
    title,
    initialCols,
    initialRows,
    maxCols,
    maxRows,
    durationMs: Math.round(durationSec * 1000),
    effectiveDurationMs: Math.round(effectiveDurationSec * 1000),
    eventCount,
    markers,
  }
}

/**
 * Parses asciicast v2 or v3 NDJSON in a single linear pass (no `split('\n')` array allocation).
 * Computes peak `maxCols × maxRows` across resize events and extracts bounded `"m"` markers.
 */
export function parseLocalCast(
  fileName: string,
  castText: string,
  sizeBytes?: number,
): LocalCastRecording {
  const scanned = scanCast(castText, true, DEFAULT_IDLE_TIME_LIMIT_SEC)
  seq += 1
  const cleanName = fileName.trim() || `uploaded-${seq}.cast`
  const computedSize = sizeBytes ?? new Blob([castText]).size

  return {
    id: `local-${Date.now().toString(36)}-${seq}`,
    name: cleanName,
    ...scanned,
    sizeBytes: computedSize,
    loadedAtMs: Date.now(),
    castText,
  }
}

/**
 * Extracts full metadata (peak canvas, compressed duration, and `"m"` operation markers)
 * from any asciicast v2/v3 payload (used for both gateway recordings and local uploads).
 */
export function parseCastMetadata(
  castText: string,
  idleTimeLimitSec: number = DEFAULT_IDLE_TIME_LIMIT_SEC,
): CastMetadata | null {
  try {
    return scanCast(castText, false, idleTimeLimitSec)
  } catch {
    return null
  }
}

/**
 * Extracts bounded `"m"` operation markers from any asciicast v2/v3 payload.
 */
export function parseCastMarkers(
  castText: string,
  idleTimeLimitSec: number = DEFAULT_IDLE_TIME_LIMIT_SEC,
): readonly CastMarker[] {
  return parseCastMetadata(castText, idleTimeLimitSec)?.markers ?? []
}

export async function readAndStoreCastFile(file: File): Promise<LocalCastRecording> {
  if (file.size === 0) {
    throw new Error('The selected .cast file is empty.')
  }
  if (file.size > MAX_LOCAL_CAST_BYTES) {
    throw new Error('File exceeds the 64 MiB browser replay limit.')
  }
  const text = await file.text()
  const entry = parseLocalCast(file.name, text, file.size)
  saveLocalCast(entry)
  return entry
}
