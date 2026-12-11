import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { ChangeEvent, DragEvent } from 'react'
import { useEffect, useRef, useState } from 'react'
import { Link, useNavigate } from 'react-router'
import {
  Checkbox,
  CommandDialog,
  FrameReveal,
  HatchDivider,
  SectionRuler,
  StableLabel,
  ThemeToggle,
} from '../components/BlueprintPrimitives.tsx'
import { EnvironmentDefaultsSection } from '../components/EnvironmentDefaultsPanel.tsx'
import {
  NetworkDefaultsSection,
  SessionNetworkModal,
} from '../components/NetworkPolicyPanel.tsx'
import { WorkspacesSection } from '../components/WorkspacesSection.tsx'
import {
  clearToken,
  createSession,
  deleteRecording,
  deleteSession,
  formatBytes,
  formatDuration,
  getGatewayInfo,
  getNetworkSettings,
  getToken,
  listRecordings,
  listSessions,
  setToken,
  type CgroupStats,
  type EgressPolicy,
  type NetworkMode,
  type RecordingStatus,
  type SessionSummary,
} from '../lib/api.ts'
import { readAndStoreCastFile, removeLocalCast, useLocalCasts } from '../lib/localCast.ts'
import {
  NETWORK_MODES,
  formatDenyCidrs,
  formatLoopbackPorts,
  formatNetworkModeLabel,
  networkModeTone,
  parseDenyCidrs,
  parseLoopbackPorts,
} from '../lib/network.ts'
import { useTheme } from '../lib/theme.ts'

const RULER_SECTIONS = [
  { id: 'overview', index: '00', title: 'Overview' },
  { id: 'create-session', index: '01', title: 'Create Session' },
  { id: 'active-sessions', index: '02', title: 'Sessions' },
  { id: 'workspaces', index: '03', title: 'Workspaces' },
  { id: 'recordings', index: '04', title: 'Recordings' },
] as const

const CREATE_LABELS = ['Create', 'Creating…'] as const
const ENCODING_OPTIONS = [
  'utf-8',
  'gbk',
  'gb18030',
  'big5',
  'shift_jis',
  'euc-jp',
  'euc-kr',
  'iso-8859-1',
  'iso-8859-2',
  'iso-8859-5',
  'iso-8859-15',
  'windows-1250',
  'windows-1251',
  'windows-1252',
  'koi8-r',
  'koi8-u',
] as const

function formatMem(stats: CgroupStats | null): string {
  if (!stats) return '—'
  const curMb = (stats.memory_current / (1024 * 1024)).toFixed(1)
  if (stats.memory_max === null) return `${curMb} MiB`
  const maxMb = (stats.memory_max / (1024 * 1024)).toFixed(0)
  return `${curMb} / ${maxMb} MiB`
}

function formatCpu(stats: CgroupStats | null): string {
  if (!stats) return '—'
  return `${(stats.cpu_usage_usec / 1_000_000).toFixed(2)} s`
}

function recordingVisual(status: RecordingStatus): { color: string; symbol: string } {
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

function stateVisual(state: SessionSummary['state']): { color: string; symbol: string } {
  switch (state) {
    case 'running':
      return { color: 'var(--allow)', symbol: '●' }
    case 'starting':
      return { color: 'var(--warn)', symbol: '◐' }
    case 'closing':
      return { color: 'var(--deny)', symbol: '○' }
  }
}

/** Session list with keyset pagination; polling interval ≥ 1s (AGENTS.md §5). */
export function Dashboard() {
  const queryClient = useQueryClient()
  const navigate = useNavigate()
  const { setPreference } = useTheme()
  const [cursors, setCursors] = useState<(string | null)[]>([null])
  const after = cursors[cursors.length - 1] ?? null
  const [recCursors, setRecCursors] = useState<(string | null)[]>([null])
  const recBefore = recCursors[recCursors.length - 1] ?? null
  const [hasToken, setHasToken] = useState(() => getToken() !== null)
  const [cmdOpen, setCmdOpen] = useState(false)
  const castInputRef = useRef<HTMLInputElement>(null)
  const [castErr, setCastErr] = useState<string | null>(null)
  const [castDragging, setCastDragging] = useState(false)
  const [overrideNetwork, setOverrideNetwork] = useState(false)
  const [networkModeOverride, setNetworkModeOverride] = useState<NetworkMode | null>(null)
  const [egressPublicOverride, setEgressPublicOverride] = useState<boolean | null>(null)
  const [egressPortsOverride, setEgressPortsOverride] = useState<string | null>(null)
  const [egressCidrsOverride, setEgressCidrsOverride] = useState<string | null>(null)
  const [networkModalSessionId, setNetworkModalSessionId] = useState<string | null>(null)
  const [encodingOverride, setEncodingOverride] = useState<string | null>(null)
  const [formErr, setFormErr] = useState<string | null>(null)
  const localCasts = useLocalCasts()

  const handleCastFile = async (file: File) => {
    setCastErr(null)
    try {
      const entry = await readAndStoreCastFile(file)
      void navigate(`/replay/local/${encodeURIComponent(entry.id)}`)
    } catch (err) {
      setCastErr(err instanceof Error ? err.message : 'Failed to parse .cast file.')
    }
  }

  const handleCastInputChange = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (file) void handleCastFile(file)
  }

  const handleCastDragOver = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.types.includes('Files')) return
    e.preventDefault()
    if (!castDragging) setCastDragging(true)
  }

  const handleCastDragLeave = (e: DragEvent<HTMLDivElement>) => {
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
      setCastDragging(false)
    }
  }

  const handleCastDrop = (e: DragEvent<HTMLDivElement>) => {
    e.preventDefault()
    setCastDragging(false)
    const file = e.dataTransfer.files[0]
    if (file) void handleCastFile(file)
  }

  const { data: info, isPending: infoPending } = useQuery({
    queryKey: ['gateway-info'],
    queryFn: ({ signal }) => getGatewayInfo(signal),
    staleTime: 60_000,
    retry: false,
  })
  const authRequired = info?.auth_required ?? true
  const canAccess = !authRequired || hasToken
  const { data: networkSettings } = useQuery({
    queryKey: ['network-settings'],
    queryFn: ({ signal }) => getNetworkSettings(signal),
    enabled: canAccess,
    staleTime: 30_000,
  })
  const globalNetworkMode: NetworkMode =
    networkSettings?.default_network_mode ?? info?.default_network_mode ?? 'host'
  const effectiveNetworkMode: NetworkMode = overrideNetwork
    ? (networkModeOverride ?? globalNetworkMode)
    : globalNetworkMode
  const effectiveEgressPublic =
    egressPublicOverride ?? networkSettings?.egress_policy.allow_public_internet ?? true
  const effectiveEgressPorts =
    egressPortsOverride ?? formatLoopbackPorts(networkSettings?.egress_policy.allow_loopback_ports)
  const effectiveEgressCidrs =
    egressCidrsOverride ?? formatDenyCidrs(networkSettings?.egress_policy.deny_cidrs)
  const effectiveEncoding = encodingOverride ?? info?.default_encoding ?? 'utf-8'

  const { data, error, isPending } = useQuery({
    queryKey: ['sessions', after],
    queryFn: ({ signal }) => listSessions(after, signal),
    refetchInterval: 2000,
    placeholderData: keepPreviousData,
    enabled: canAccess,
  })

  const { data: recData, error: recError } = useQuery({
    queryKey: ['recordings', recBefore],
    queryFn: ({ signal }) => listRecordings(recBefore, signal),
    refetchInterval: 4000,
    placeholderData: keepPreviousData,
    enabled: canAccess,
  })

  const createMut = useMutation({
    mutationFn: createSession,
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ['sessions'] })
      await queryClient.invalidateQueries({ queryKey: ['recordings'] })
    },
  })

  const deleteMut = useMutation({
    mutationFn: deleteSession,
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ['sessions'] })
      await queryClient.invalidateQueries({ queryKey: ['recordings'] })
    },
  })

  const deleteRecMut = useMutation({
    mutationFn: deleteRecording,
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ['recordings'] })
    },
  })

  useEffect(() => {
    if (!canAccess) return
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setCmdOpen((prev) => !prev)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [canAccess])

  if (!hasToken && infoPending) {
    return (
      <div className="flex min-h-full items-center justify-center bg-[var(--bg)] p-6">
        <div className="mc-frame mc-frame-static px-8 py-6 text-center">
          <span className="mc-corner mc-corner-tl" aria-hidden="true" />
          <span className="mc-corner mc-corner-tr" aria-hidden="true" />
          <span className="mc-corner mc-corner-br" aria-hidden="true" />
          <span className="mc-corner mc-corner-bl" aria-hidden="true" />
          <p className="mc-mono text-xs tracking-wider text-[var(--text-2)] uppercase">
            Connecting…
          </p>
        </div>
      </div>
    )
  }

  if (!canAccess) {
    return (
      <div className="flex min-h-full flex-col bg-[var(--bg)]">
        <header className="mc-header">
          <div className="mx-auto flex max-w-6xl items-center justify-between px-6 py-2.5">
            <span className="mc-mono text-xs tracking-widest text-[var(--text-2)] uppercase">
              zelcage // gateway
            </span>
            <ThemeToggle compact />
          </div>
        </header>

        <main className="mx-auto flex w-full max-w-md flex-1 flex-col justify-center px-6 py-12">
          <FrameReveal label="AUTH 00" innerClassName="p-6 sm:p-8">
            <form
              className="flex flex-col gap-4"
              action={(form) => {
                const token = form.get('token')
                if (typeof token === 'string' && token.length > 0) {
                  setToken(token)
                  setHasToken(true)
                }
              }}
            >
              <div>
                <p className="mc-mono text-[11px] tracking-widest text-[var(--text-3)] uppercase">
                  Sandboxed Zellij Console
                </p>
                <h1 className="mt-1 text-2xl font-semibold text-[var(--text)]">zelcage</h1>
                <p className="mt-1 text-sm text-[var(--text-2)]">
                  Enter your gateway bearer token to inspect sessions and attach terminals.
                </p>
              </div>

              <label className="flex flex-col gap-1.5 text-xs text-[var(--text-2)]">
                <span className="mc-mono uppercase tracking-wider">Gateway Token</span>
                <input
                  name="token"
                  type="password"
                  required
                  autoComplete="current-password"
                  placeholder="Gateway token"
                  className="mc-input w-full"
                />
              </label>

              <button type="submit" className="mc-btn mc-btn-primary w-full">
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                Sign in
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
            </form>
          </FrameReveal>
        </main>
      </div>
    )
  }

  const sessions = data?.items ?? []
  const recordings = recData?.items ?? []
  const runningCount = sessions.filter((s) => s.state === 'running').length
  const totalMemMiB = sessions.reduce(
    (sum, s) => sum + (s.stats ? s.stats.memory_current / (1024 * 1024) : 0),
    0,
  )
  const totalPids = sessions.reduce((sum, s) => sum + (s.stats ? s.stats.pids_current : 0), 0)

  const commandItems = [
    ...RULER_SECTIONS.map((s) => ({
      id: `section-${s.id}`,
      label: `Jump to ${s.index} ${s.title}`,
      meta: `#${s.id}`,
      onSelect: () => {
        document.getElementById(s.id)?.scrollIntoView({ behavior: 'smooth' })
      },
    })),
    ...sessions.map((s) => ({
      id: `session-${s.session_id}`,
      label: `Attach ${s.name ?? s.session_id.slice(0, 12)}`,
      meta: `${s.state} · ${s.session_id.slice(0, 8)}`,
      onSelect: () => {
        void navigate(`/session/${s.session_id}`)
      },
    })),
    {
      id: 'replay-local',
      label: 'Replay local .cast file…',
      meta: 'local',
      onSelect: () => {
        void navigate('/replay/local')
      },
    },
    {
      id: 'theme-light',
      label: 'Appearance: Light (Drafting Paper)',
      meta: 'theme',
      onSelect: () => setPreference('light'),
    },
    {
      id: 'theme-dark',
      label: 'Appearance: Dark (Charcoal)',
      meta: 'theme',
      onSelect: () => setPreference('dark'),
    },
    {
      id: 'theme-system',
      label: 'Appearance: Follow System',
      meta: 'theme',
      onSelect: () => setPreference('system'),
    },
  ]

  return (
    <div className="min-h-full bg-[var(--bg)] text-[var(--text)]">
      <header className="mc-header">
        <div className="mx-auto flex max-w-6xl items-center justify-between gap-3 px-6 py-2.5">
          <div className="flex min-w-0 items-center gap-3">
            <span className="mc-mono text-xs font-medium tracking-widest text-[var(--text)] uppercase">
              zelcage
            </span>
            <span className="hidden text-[var(--border-strong)] sm:inline" aria-hidden="true">
              /
            </span>
            <span className="mc-mono hidden truncate text-xs text-[var(--text-3)] sm:inline">
              {info?.version ? `v${info.version}` : 'gateway'}
            </span>
          </div>

          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => setCmdOpen(true)}
              className="mc-btn mc-btn-compact hidden sm:inline-flex"
              title="Open command palette (Ctrl+K / ⌘K)"
            >
              <span className="mc-bracket-glyph" aria-hidden="true">
                [
              </span>
              ⌘K
              <span className="mc-bracket-glyph" aria-hidden="true">
                ]
              </span>
            </button>

            <ThemeToggle compact />

            {authRequired ? (
              <button
                type="button"
                className="mc-btn mc-btn-compact"
                onClick={() => {
                  clearToken()
                  setHasToken(false)
                }}
              >
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                Sign out
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
            ) : (
              <span
                className="mc-mono inline-flex min-h-[1.875rem] items-center gap-1.5 border border-[var(--border)] bg-[var(--surface)] px-2.5 text-xs"
                style={{ color: 'var(--allow)' }}
              >
                <span aria-hidden="true">●</span>
                No-token mode
              </span>
            )}
          </div>
        </div>
      </header>

      <SectionRuler sections={RULER_SECTIONS} />

      <main className="mx-auto max-w-6xl space-y-6 px-6 py-8">
        <section id="overview" className="space-y-5">
          <div className="flex flex-wrap items-end justify-between gap-4">
            <div className="min-w-0">
              <p className="mc-mono text-xs tracking-widest text-[var(--text-3)] uppercase">
                00 // Sandbox Control Surface
              </p>
              <h1 className="mt-1 text-3xl font-semibold text-[var(--text)] sm:text-4xl">
                zelcage Sessions
              </h1>
              <p className="mt-1.5 max-w-[62ch] text-sm text-[var(--text-2)]">
                Sandboxed Zellij instances &amp; live cgroup metrics
              </p>
            </div>
            <div className="mc-mono flex items-center gap-2 text-xs text-[var(--text-3)]">
              <span
                className="inline-block h-2 w-2"
                style={{ backgroundColor: 'var(--allow)' }}
                aria-hidden="true"
              />
              <span>POLLING 2.0s</span>
            </div>
          </div>

          <FrameReveal label="FRAME 00 · TELEMETRY" delayMs={0}>
            <div className="mc-kpi-grid">
              <div className="mc-kpi-cell">
                <p className="mc-mono text-[11px] tracking-wider text-[var(--text-3)] uppercase">
                  Sessions
                </p>
                <p className="mc-mono mc-tabular mt-1 text-2xl font-medium text-[var(--text)]">
                  {sessions.length}
                </p>
              </div>
              <div className="mc-kpi-cell">
                <p className="mc-mono text-[11px] tracking-wider text-[var(--text-3)] uppercase">
                  Running
                </p>
                <p
                  className="mc-mono mc-tabular mt-1 text-2xl font-medium"
                  style={{ color: runningCount > 0 ? 'var(--allow)' : 'var(--text)' }}
                >
                  {runningCount}
                </p>
              </div>
              <div className="mc-kpi-cell">
                <p className="mc-mono text-[11px] tracking-wider text-[var(--text-3)] uppercase">
                  Memory Footprint
                </p>
                <p className="mc-mono mc-tabular mt-1 text-2xl font-medium text-[var(--text)]">
                  {totalMemMiB.toFixed(1)}{' '}
                  <span className="text-xs font-normal text-[var(--text-3)]">MiB</span>
                </p>
              </div>
              <div className="mc-kpi-cell">
                <p className="mc-mono text-[11px] tracking-wider text-[var(--text-3)] uppercase">
                  Active PIDs
                </p>
                <p className="mc-mono mc-tabular mt-1 text-2xl font-medium text-[var(--text)]">
                  {totalPids}
                </p>
              </div>
            </div>
          </FrameReveal>
        </section>

        <HatchDivider />

        <FrameReveal
          id="create-session"
          label="FRAME 01 · PROVISION"
          delayMs={120}
          innerClassName="p-5 sm:p-6"
        >
          <div className="mb-4 flex items-baseline justify-between gap-2">
            <h2 className="text-lg font-semibold text-[var(--text)]">Create Session</h2>
            <span className="mc-mono text-[11px] text-[var(--text-3)]">cgroup v2 isolated</span>
          </div>

          <NetworkDefaultsSection
            defaults={networkSettings}
            onSaved={() => {
              setOverrideNetwork(false)
              setNetworkModeOverride(null)
              setEgressPublicOverride(null)
              setEgressPortsOverride(null)
              setEgressCidrsOverride(null)
            }}
          />

          <div className="mb-4">
            <EnvironmentDefaultsSection />
          </div>

          <form
            className="space-y-4"
            onSubmit={(e) => {
              e.preventDefault()
              setFormErr(null)
              const form = new FormData(e.currentTarget)
              const workspace = String(form.get('workspace') ?? '').trim()
              const name = String(form.get('name') ?? '').trim()
              const cols = Number(form.get('cols') ?? 120)
              const rows = Number(form.get('rows') ?? 40)
              const memory = Number(form.get('memory_max_mb') ?? 2048)
              const cpu = Number(form.get('cpu_quota_percent') ?? 200)
              const tasks = Number(form.get('tasks_max') ?? 256)
              const record = form.get('record') === 'on'

              let egressPolicy: EgressPolicy | undefined
              if (overrideNetwork && effectiveNetworkMode === 'restricted_egress') {
                const parsedPorts = parseLoopbackPorts(effectiveEgressPorts)
                if (parsedPorts.error) {
                  setFormErr(parsedPorts.error)
                  return
                }
                const parsedCidrs = parseDenyCidrs(effectiveEgressCidrs)
                if (parsedCidrs.error) {
                  setFormErr(parsedCidrs.error)
                  return
                }
                egressPolicy = {
                  allow_public_internet: effectiveEgressPublic,
                  allow_loopback_ports: parsedPorts.ports,
                  deny_cidrs: parsedCidrs.cidrs,
                }
              }

              createMut.mutate({
                ...(workspace ? { workspace } : {}),
                ...(name ? { name } : {}),
                initial_cols: Number.isFinite(cols) ? cols : 120,
                initial_rows: Number.isFinite(rows) ? rows : 40,
                encoding: effectiveEncoding,
                record,
                sandbox_policy: {
                  memory_max_mb: Number.isFinite(memory) ? memory : 2048,
                  cpu_quota_percent: Number.isFinite(cpu) ? cpu : 200,
                  tasks_max: Number.isFinite(tasks) ? tasks : 256,
                  ...(overrideNetwork
                    ? {
                        network_enabled: effectiveNetworkMode !== 'disabled',
                        network_mode: effectiveNetworkMode,
                        ...(egressPolicy ? { egress_policy: egressPolicy } : {}),
                      }
                    : {}),
                },
              })
            }}
          >
            <div className="mc-form-grid">
              <label className="flex min-w-0 flex-col gap-1 text-xs text-[var(--text-2)]">
                <span className="mc-mono text-[11px] tracking-wider uppercase">Workspace</span>
                <input
                  name="workspace"
                  placeholder="Workspace subdir (optional, e.g. my-app)"
                  aria-label="Workspace"
                  className="mc-input w-full"
                />
              </label>

              <label className="flex min-w-0 flex-col gap-1 text-xs text-[var(--text-2)]">
                <span className="mc-mono text-[11px] tracking-wider uppercase">Name</span>
                <input
                  name="name"
                  placeholder="Name (optional)"
                  aria-label="Name"
                  className="mc-input w-full"
                />
              </label>

              <label
                className="flex min-w-0 flex-col gap-1 text-xs text-[var(--text-2)]"
                data-error="Enter a column count from 40 to 300."
              >
                <span className="mc-mono text-[11px] tracking-wider uppercase">Cols</span>
                <input
                  name="cols"
                  type="number"
                  defaultValue={120}
                  min={40}
                  max={300}
                  aria-label="Cols"
                  title="Initial columns"
                  className="mc-input mc-mono mc-tabular w-full"
                />
              </label>

              <label
                className="flex min-w-0 flex-col gap-1 text-xs text-[var(--text-2)]"
                data-error="Enter a row count from 12 to 120."
              >
                <span className="mc-mono text-[11px] tracking-wider uppercase">Rows</span>
                <input
                  name="rows"
                  type="number"
                  defaultValue={40}
                  min={12}
                  max={120}
                  aria-label="Rows"
                  title="Initial rows"
                  className="mc-input mc-mono mc-tabular w-full"
                />
              </label>

              <button
                type="submit"
                disabled={createMut.isPending}
                className="mc-btn mc-btn-primary w-full sm:w-auto"
              >
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                <StableLabel
                  active={createMut.isPending ? 'Creating…' : 'Create'}
                  options={CREATE_LABELS}
                />
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
            </div>

            <details open className="mc-details">
              <summary>
                <span className="mc-details-caret" aria-hidden="true">
                  ▸
                </span>
                <span>SANDBOX POLICY LIMITS</span>
              </summary>
              <div className="mt-3 flex flex-wrap items-center gap-4 text-xs text-[var(--text-2)]">
                <label
                  className="flex items-center gap-2"
                  data-error="Enter a memory limit of at least 128 MiB."
                >
                  <span className="mc-mono">Mem (MiB)</span>
                  <input
                    name="memory_max_mb"
                    type="number"
                    defaultValue={2048}
                    min={128}
                    className="mc-input mc-mono mc-tabular min-h-8 w-24 py-1 text-xs"
                  />
                </label>
                <label
                  className="flex items-center gap-2"
                  data-error="Enter a CPU quota of at least 10%."
                >
                  <span className="mc-mono">CPU %</span>
                  <input
                    name="cpu_quota_percent"
                    type="number"
                    defaultValue={200}
                    min={10}
                    className="mc-input mc-mono mc-tabular min-h-8 w-20 py-1 text-xs"
                  />
                </label>
                <label
                  className="flex items-center gap-2"
                  data-error="Enter a task limit of at least 16."
                >
                  <span className="mc-mono">Tasks</span>
                  <input
                    name="tasks_max"
                    type="number"
                    defaultValue={256}
                    min={16}
                    className="mc-input mc-mono mc-tabular min-h-8 w-20 py-1 text-xs"
                  />
                </label>
                <div className="flex flex-wrap items-center gap-3">
                  <span
                    className="mc-mono border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-1 text-xs"
                    style={{ color: networkModeTone(globalNetworkMode) }}
                  >
                    Network: Inherit Global ({formatNetworkModeLabel(globalNetworkMode)})
                  </span>
                  <Checkbox
                    checked={overrideNetwork}
                    onChange={(e) => {
                      const next = e.currentTarget.checked
                      setOverrideNetwork(next)
                      if (!next) {
                        setNetworkModeOverride(null)
                        setEgressPublicOverride(null)
                        setEgressPortsOverride(null)
                        setEgressCidrsOverride(null)
                      }
                    }}
                    label="Override network for this session only"
                  />
                </div>
                {overrideNetwork ? (
                  <div className="flex items-center gap-2">
                    <span className="mc-mono">Session Network</span>
                    <div className="mc-seg" role="radiogroup" aria-label="Sandbox network mode">
                      {NETWORK_MODES.map((mode) => (
                        <button
                          key={mode.value}
                          type="button"
                          role="radio"
                          aria-checked={effectiveNetworkMode === mode.value}
                          onClick={() => setNetworkModeOverride(mode.value)}
                          className="mc-seg-item mc-mono text-xs"
                        >
                          {mode.label}
                        </button>
                      ))}
                    </div>
                  </div>
                ) : null}
                <label className="flex items-center gap-2">
                  <span className="mc-mono">Encoding</span>
                  <select
                    name="encoding"
                    aria-label="Terminal encoding"
                    value={effectiveEncoding}
                    onChange={(e) => setEncodingOverride(e.target.value)}
                    className="mc-input mc-mono min-h-8 py-1 text-xs"
                  >
                    {ENCODING_OPTIONS.map((enc) => (
                      <option key={enc} value={enc}>
                        {enc}
                      </option>
                    ))}
                  </select>
                </label>
                <Checkbox name="record" defaultChecked label="Record session (.cast)" />
              </div>

              {overrideNetwork && effectiveNetworkMode === 'restricted_egress' ? (
                <div className="mt-3 grid gap-3 border-t border-dashed border-[var(--border)] pt-3 text-xs text-[var(--text-2)] sm:grid-cols-3">
                  <div className="flex flex-col justify-center gap-1">
                    <Checkbox
                      checked={effectiveEgressPublic}
                      onChange={(e) => setEgressPublicOverride(e.currentTarget.checked)}
                      label="Allow public internet"
                    />
                    <span className="mc-mono text-[11px] text-[var(--text-3)]">
                      RFC 1918 / LAN / Host IPs / IMDS blocked
                    </span>
                  </div>
                  <label className="flex flex-col gap-1">
                    <span className="mc-mono text-[11px] text-[var(--text-3)] uppercase">
                      Allowed loopback ports
                    </span>
                    <input
                      name="egress_allow_loopback_ports"
                      value={effectiveEgressPorts}
                      onChange={(e) => setEgressPortsOverride(e.currentTarget.value)}
                      placeholder="e.g. 3000,8080"
                      className="mc-input mc-mono min-h-8 py-1 text-xs"
                    />
                  </label>
                  <label className="flex flex-col gap-1">
                    <span className="mc-mono text-[11px] text-[var(--text-3)] uppercase">
                      Extra deny CIDRs
                    </span>
                    <input
                      name="egress_deny_cidrs"
                      value={effectiveEgressCidrs}
                      onChange={(e) => setEgressCidrsOverride(e.currentTarget.value)}
                      placeholder="e.g. 203.0.113.0/24"
                      className="mc-input mc-mono min-h-8 py-1 text-xs"
                    />
                  </label>
                </div>
              ) : null}
            </details>
          </form>

          {formErr ? (
            <p className="mc-mono mt-3 text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {formErr}
            </p>
          ) : null}
          {createMut.error ? (
            <p className="mc-mono mt-3 text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {createMut.error.message}
            </p>
          ) : null}
        </FrameReveal>

        <HatchDivider />

        <div className="space-y-3">
          {isPending ? (
            <p className="mc-mono text-xs text-[var(--text-3)]">Loading sessions…</p>
          ) : null}
          {error ? (
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {error.message}
            </p>
          ) : null}
          {deleteMut.error ? (
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {deleteMut.error.message}
            </p>
          ) : null}

          <FrameReveal id="active-sessions" label="FRAME 02 · ACTIVE SESSIONS" delayMs={240}>
            <div
              className="mc-scroll-pane overflow-x-auto"
              tabIndex={0}
              role="region"
              aria-label="Active sessions"
            >
              <table className="mc-table">
                <thead>
                  <tr>
                    <th>Session</th>
                    <th>Name</th>
                    <th>Workspace</th>
                    <th>Network</th>
                    <th>State</th>
                    <th>Memory</th>
                    <th>CPU Time</th>
                    <th>PIDs</th>
                    <th className="text-right">Action</th>
                  </tr>
                </thead>
                <tbody>
                  {sessions.length === 0 ? (
                    <tr>
                      <td
                        colSpan={9}
                        className="mc-mono px-4 py-10 text-center text-xs text-[var(--text-3)]"
                      >
                        No active sessions
                      </td>
                    </tr>
                  ) : null}
                  {sessions.map((s) => {
                    const visual = stateVisual(s.state)
                    return (
                      <tr key={s.session_id} data-session-id={s.session_id}>
                        <td className="mc-mono text-xs">
                          <Link
                            className="font-medium underline decoration-[var(--border-strong)] underline-offset-4 transition-colors hover:decoration-[var(--accent)]"
                            style={{ color: 'var(--accent)' }}
                            to={`/session/${s.session_id}`}
                          >
                            {s.session_id.slice(0, 12)}
                          </Link>
                        </td>
                        <td className="max-w-[14rem] truncate text-[var(--text)]">
                          {s.name ?? <span className="text-[var(--text-3)]">—</span>}
                        </td>
                        <td className="mc-mono max-w-[18rem] truncate text-xs text-[var(--text-2)]">
                          {s.workspace}
                        </td>
                        <td>
                          <button
                            type="button"
                            onClick={() => setNetworkModalSessionId(s.session_id)}
                            className="mc-btn mc-btn-compact mc-mono text-xs"
                            style={{ color: networkModeTone(s.network_mode) }}
                            title={
                              s.network_mode === 'restricted_egress'
                                ? 'Configure restricted egress policy'
                                : 'Inspect session network mode'
                            }
                          >
                            {formatNetworkModeLabel(s.network_mode)}
                          </button>
                        </td>
                        <td>
                          <span
                            className="mc-mono inline-flex items-center gap-1.5 border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5 text-xs"
                            style={{ color: visual.color }}
                          >
                            <span aria-hidden="true">{visual.symbol}</span>
                            {s.state}
                          </span>
                        </td>
                        <td
                          className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]"
                          data-testid="cell-memory"
                        >
                          {formatMem(s.stats)}
                        </td>
                        <td
                          className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]"
                          data-testid="cell-cpu"
                        >
                          {formatCpu(s.stats)}
                        </td>
                        <td
                          className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]"
                          data-testid="cell-pids"
                        >
                          {s.stats ? s.stats.pids_current : '—'}
                        </td>
                        <td className="text-right">
                          <button
                            type="button"
                            disabled={deleteMut.isPending}
                            className="mc-btn mc-btn-danger mc-btn-compact"
                            onClick={() => deleteMut.mutate(s.session_id)}
                          >
                            <span className="mc-bracket-glyph" aria-hidden="true">
                              [
                            </span>
                            Destroy
                            <span className="mc-bracket-glyph" aria-hidden="true">
                              ]
                            </span>
                          </button>
                        </td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
          </FrameReveal>

          <div className="flex items-center justify-between pt-1">
            <span className="mc-mono mc-tabular text-xs text-[var(--text-3)]">
              PAGE {String(cursors.length).padStart(2, '0')}
            </span>
            <div className="flex gap-2">
              <button
                type="button"
                className="mc-btn mc-btn-compact"
                disabled={cursors.length <= 1}
                onClick={() => setCursors((c) => c.slice(0, -1))}
              >
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                Prev
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
              <button
                type="button"
                className="mc-btn mc-btn-compact"
                disabled={!data?.next_cursor}
                onClick={() => {
                  const next = data?.next_cursor
                  if (next) setCursors((c) => [...c, next])
                }}
              >
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                Next
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
            </div>
          </div>
        </div>

        <HatchDivider />

        <WorkspacesSection />

        <HatchDivider />

        <div
          className="space-y-3"
          onDragOver={handleCastDragOver}
          onDragLeave={handleCastDragLeave}
          onDrop={handleCastDrop}
        >
          {recError ? (
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {recError.message}
            </p>
          ) : null}
          {deleteRecMut.error ? (
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {deleteRecMut.error.message}
            </p>
          ) : null}
          {castErr ? (
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {castErr}
            </p>
          ) : null}

          <FrameReveal
            id="recordings"
            label="FRAME 04 · RECORDINGS & REPLAY"
            delayMs={320}
            className={castDragging ? 'bg-[var(--bg-subtle)]' : ''}
          >
            <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[var(--border)] px-5 py-3.5">
              <div className="min-w-0">
                <h2 className="text-lg font-semibold text-[var(--text)]">
                  Recordings &amp; Replay
                </h2>
                <p className="mc-mono text-[11px] text-[var(--text-3)]">
                  Gateway .cast recordings &amp; local asciicast v2/v3 upload
                </p>
              </div>
              <div className="flex items-center gap-3">
                <span className="mc-mono hidden text-[11px] text-[var(--text-3)] sm:inline">
                  {castDragging ? 'Drop .cast file to replay' : 'or drop .cast here'}
                </span>
                <input
                  ref={castInputRef}
                  type="file"
                  accept=".cast,.txt,application/x-asciicast,application/json"
                  onChange={handleCastInputChange}
                  className="hidden"
                  aria-label="Upload .cast file for replay"
                />
                <button
                  type="button"
                  onClick={() => castInputRef.current?.click()}
                  className="mc-btn mc-btn-compact"
                  data-testid="upload-cast-btn"
                >
                  <span className="mc-bracket-glyph" aria-hidden="true">
                    [
                  </span>
                  Upload .cast
                  <span className="mc-bracket-glyph" aria-hidden="true">
                    ]
                  </span>
                </button>
              </div>
            </div>

            <div
              className="mc-scroll-pane overflow-x-auto"
              tabIndex={0}
              role="region"
              aria-label="Session recordings"
            >
              <table className="mc-table">
                <thead>
                  <tr>
                    <th>Session</th>
                    <th>Name</th>
                    <th>Status</th>
                    <th>Peak Canvas</th>
                    <th>Duration</th>
                    <th>Size</th>
                    <th className="text-right">Action</th>
                  </tr>
                </thead>
                <tbody>
                  {recordings.length === 0 && localCasts.length === 0 ? (
                    <tr>
                      <td
                        colSpan={7}
                        className="mc-mono px-4 py-10 text-center text-xs text-[var(--text-3)]"
                      >
                        No recordings yet — upload a .cast file above or enable recording on a new
                        session.
                      </td>
                    </tr>
                  ) : null}
                  {localCasts.map((c) => (
                    <tr key={c.id} data-local-cast-id={c.id}>
                      <td className="mc-mono text-xs">
                        <Link
                          className="font-medium underline decoration-[var(--border-strong)] underline-offset-4 transition-colors hover:decoration-[var(--accent)]"
                          style={{ color: 'var(--accent)' }}
                          to={`/replay/local/${encodeURIComponent(c.id)}`}
                        >
                          local · v{c.version}
                        </Link>
                      </td>
                      <td className="max-w-[14rem] truncate text-[var(--text)]" title={c.name}>
                        {c.title ?? c.name}
                      </td>
                      <td>
                        <span
                          className="mc-mono inline-flex items-center gap-1.5 border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5 text-xs"
                          style={{ color: 'var(--idle)' }}
                        >
                          <span aria-hidden="true">◇</span>
                          local
                        </span>
                      </td>
                      <td className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]">
                        {c.maxCols}×{c.maxRows}
                      </td>
                      <td className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]">
                        {formatDuration(c.durationMs)}
                      </td>
                      <td className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]">
                        {formatBytes(c.sizeBytes)}
                      </td>
                      <td className="space-x-2 text-right whitespace-nowrap">
                        <Link
                          to={`/replay/local/${encodeURIComponent(c.id)}`}
                          className="mc-btn mc-btn-compact inline-flex"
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
                          className="mc-btn mc-btn-danger mc-btn-compact"
                          onClick={() => removeLocalCast(c.id)}
                          title="Remove uploaded .cast from browser memory"
                        >
                          <span className="mc-bracket-glyph" aria-hidden="true">
                            [
                          </span>
                          Remove
                          <span className="mc-bracket-glyph" aria-hidden="true">
                            ]
                          </span>
                        </button>
                      </td>
                    </tr>
                  ))}
                  {recordings.map((r) => {
                    const rv = recordingVisual(r.status)
                    return (
                      <tr key={r.session_id} data-recording-id={r.session_id}>
                        <td className="mc-mono text-xs">
                          <Link
                            className="font-medium underline decoration-[var(--border-strong)] underline-offset-4 transition-colors hover:decoration-[var(--accent)]"
                            style={{ color: 'var(--accent)' }}
                            to={`/replay/${r.session_id}`}
                          >
                            {r.session_id.slice(0, 12)}
                          </Link>
                        </td>
                        <td className="max-w-[14rem] truncate text-[var(--text)]">
                          {r.name ?? <span className="text-[var(--text-3)]">—</span>}
                        </td>
                        <td>
                          <span
                            className="mc-mono inline-flex items-center gap-1.5 border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5 text-xs"
                            style={{ color: rv.color }}
                          >
                            <span aria-hidden="true">{rv.symbol}</span>
                            {r.status}
                          </span>
                        </td>
                        <td className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]">
                          {r.max_cols}×{r.max_rows}
                        </td>
                        <td className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]">
                          {formatDuration(r.duration_ms)}
                        </td>
                        <td className="mc-mono mc-tabular whitespace-nowrap text-xs text-[var(--text)]">
                          {formatBytes(r.size_bytes)}
                        </td>
                        <td className="space-x-2 text-right whitespace-nowrap">
                          <Link
                            to={`/replay/${r.session_id}`}
                            className="mc-btn mc-btn-compact inline-flex"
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
                            disabled={r.status === 'recording' || deleteRecMut.isPending}
                            className="mc-btn mc-btn-danger mc-btn-compact"
                            onClick={() => deleteRecMut.mutate(r.session_id)}
                            title={
                              r.status === 'recording'
                                ? 'Close session before deleting recording'
                                : 'Delete .cast recording'
                            }
                          >
                            <span className="mc-bracket-glyph" aria-hidden="true">
                              [
                            </span>
                            Delete
                            <span className="mc-bracket-glyph" aria-hidden="true">
                              ]
                            </span>
                          </button>
                        </td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
          </FrameReveal>

          <div className="flex items-center justify-between pt-1">
            <span className="mc-mono mc-tabular text-xs text-[var(--text-3)]">
              PAGE {String(recCursors.length).padStart(2, '0')}
            </span>
            <div className="flex gap-2">
              <button
                type="button"
                className="mc-btn mc-btn-compact"
                disabled={recCursors.length <= 1}
                onClick={() => setRecCursors((c) => c.slice(0, -1))}
              >
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                Prev
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
              <button
                type="button"
                className="mc-btn mc-btn-compact"
                disabled={!recData?.next_cursor}
                onClick={() => {
                  const next = recData?.next_cursor
                  if (next) setRecCursors((c) => [...c, next])
                }}
              >
                <span className="mc-bracket-glyph" aria-hidden="true">
                  [
                </span>
                Next
                <span className="mc-bracket-glyph" aria-hidden="true">
                  ]
                </span>
              </button>
            </div>
          </div>
        </div>
      </main>

      <CommandDialog open={cmdOpen} onClose={() => setCmdOpen(false)} items={commandItems} />
      <SessionNetworkModal
        sessionId={networkModalSessionId}
        onClose={() => setNetworkModalSessionId(null)}
      />
    </div>
  )
}
