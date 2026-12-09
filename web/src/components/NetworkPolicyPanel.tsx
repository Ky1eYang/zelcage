import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { FormEvent } from 'react'
import { useEffect, useId, useRef, useState } from 'react'
import {
  getSessionNetwork,
  updateNetworkSettings,
  updateSessionNetwork,
  type NetworkDefaultsView,
  type NetworkMode,
  type SessionNetworkView,
} from '../lib/api.ts'
import {
  NETWORK_MODES,
  formatDenyCidrs,
  formatLoopbackPorts,
  formatNetworkModeLabel,
  networkModeTone,
  parseDenyCidrs,
  parseLoopbackPorts,
} from '../lib/network.ts'
import { Checkbox } from './BlueprintPrimitives.tsx'

interface GuardrailsSummaryProps {
  builtinDenyCidrs: readonly string[]
  hostProtectedIps: readonly string[]
  protectedGatewayPort?: number | null | undefined
}

function GuardrailsSummary({
  builtinDenyCidrs,
  hostProtectedIps,
  protectedGatewayPort,
}: GuardrailsSummaryProps) {
  return (
    <details className="mc-details mt-3">
      <summary>
        <span className="mc-details-caret" aria-hidden="true">
          ▸
        </span>
        <span>
          IMMUTABLE GUARDRAILS ({builtinDenyCidrs.length} built-in CIDRs
          {hostProtectedIps.length > 0 ? ` · ${hostProtectedIps.length} host IPs` : ''}
          {protectedGatewayPort ? ` · gateway :${protectedGatewayPort}` : ''})
        </span>
      </summary>
      <div className="mc-mono mt-2 space-y-1.5 text-[11px] text-[var(--text-3)]">
        <p>Built-in blocked CIDRs: {builtinDenyCidrs.join(', ')}</p>
        <p>
          Host protected interface IPs:{' '}
          {hostProtectedIps.length > 0 ? hostProtectedIps.join(', ') : 'none detected'}
        </p>
        {protectedGatewayPort ? (
          <p>Protected gateway loopback port: {protectedGatewayPort} (always denied)</p>
        ) : null}
      </div>
    </details>
  )
}

interface NetworkDefaultsFormProps {
  defaults: NetworkDefaultsView
  savedNotice: string | null
  onSaved: (mode: NetworkMode) => void
  onDirtyEdit: () => void
}

function NetworkDefaultsForm({
  defaults,
  savedNotice,
  onSaved,
  onDirtyEdit,
}: NetworkDefaultsFormProps) {
  const queryClient = useQueryClient()
  const [mode, setMode] = useState<NetworkMode>(defaults.default_network_mode)
  const [allowPublic, setAllowPublic] = useState(defaults.egress_policy.allow_public_internet)
  const [portsText, setPortsText] = useState(() =>
    formatLoopbackPorts(defaults.egress_policy.allow_loopback_ports),
  )
  const [cidrsText, setCidrsText] = useState(() =>
    formatDenyCidrs(defaults.egress_policy.deny_cidrs),
  )
  const [localErr, setLocalErr] = useState<string | null>(null)

  const isDirty =
    mode !== defaults.default_network_mode ||
    allowPublic !== defaults.egress_policy.allow_public_internet ||
    portsText.trim() !== formatLoopbackPorts(defaults.egress_policy.allow_loopback_ports) ||
    cidrsText.trim() !== formatDenyCidrs(defaults.egress_policy.deny_cidrs)

  const saveMut = useMutation({
    mutationFn: updateNetworkSettings,
    onSuccess: async (updated) => {
      await queryClient.invalidateQueries({ queryKey: ['network-settings'] })
      await queryClient.invalidateQueries({ queryKey: ['gateway-info'] })
      onSaved(updated.default_network_mode)
    },
  })

  const handleSubmit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    setLocalErr(null)
    const parsedPorts = parseLoopbackPorts(portsText)
    if (parsedPorts.error) {
      setLocalErr(parsedPorts.error)
      return
    }
    const parsedCidrs = parseDenyCidrs(cidrsText)
    if (parsedCidrs.error) {
      setLocalErr(parsedCidrs.error)
      return
    }
    saveMut.mutate({
      default_network_mode: mode,
      egress_policy: {
        allow_public_internet: allowPublic,
        allow_loopback_ports: parsedPorts.ports,
        deny_cidrs: parsedCidrs.cidrs,
      },
    })
  }

  return (
    <form onSubmit={handleSubmit} className="mt-3 space-y-3 text-xs text-[var(--text-2)]">
      <p className="mc-mono text-[11px] text-[var(--text-3)]">
        Applies globally to ALL subsequent new sessions (Web UI and external MCP) for this
        zelcage process lifetime; resets to CLI startup flags on gateway restart.
      </p>

      <div className="flex flex-wrap items-center gap-4">
        <div className="flex items-center gap-2">
          <span className="mc-mono">Global Mode</span>
          <div className="mc-seg" role="radiogroup" aria-label="Global runtime network mode">
            {NETWORK_MODES.map((opt) => (
              <button
                key={opt.value}
                type="button"
                role="radio"
                aria-checked={mode === opt.value}
                onClick={() => {
                  setMode(opt.value)
                  onDirtyEdit()
                }}
                className="mc-seg-item mc-mono text-xs"
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>

        {isDirty ? (
          <span className="mc-mono text-[11px]" style={{ color: 'var(--warn)' }}>
            [UNSAVED] Click Save to activate
          </span>
        ) : null}
      </div>

      {mode === 'restricted_egress' ? (
        <div className="grid gap-3 border-t border-dashed border-[var(--border)] pt-3 sm:grid-cols-3">
          <div className="flex flex-col justify-center gap-1">
            <Checkbox
              checked={allowPublic}
              onChange={(e) => {
                setAllowPublic(e.currentTarget.checked)
                onDirtyEdit()
              }}
              label="Allow public internet"
            />
            <span className="mc-mono text-[11px] text-[var(--text-3)]">
              Web &amp; MCP cannot exceed this policy
            </span>
          </div>
          <label className="flex flex-col gap-1">
            <span className="mc-mono text-[11px] text-[var(--text-3)] uppercase">
              Default allowed loopback ports
            </span>
            <input
              value={portsText}
              onChange={(e) => {
                setPortsText(e.currentTarget.value)
                onDirtyEdit()
              }}
              placeholder="e.g. 3000, 8080"
              className="mc-input mc-mono min-h-8 py-1 text-xs"
            />
          </label>
          <label className="flex flex-col gap-1">
            <span className="mc-mono text-[11px] text-[var(--text-3)] uppercase">
              Extra deny CIDRs (global)
            </span>
            <input
              value={cidrsText}
              onChange={(e) => {
                setCidrsText(e.currentTarget.value)
                onDirtyEdit()
              }}
              placeholder="e.g. 203.0.113.0/24"
              className="mc-input mc-mono min-h-8 py-1 text-xs"
            />
          </label>
        </div>
      ) : null}

      <GuardrailsSummary
        builtinDenyCidrs={defaults.builtin_deny_cidrs}
        hostProtectedIps={defaults.host_protected_ips}
        protectedGatewayPort={defaults.protected_gateway_port}
      />

      <div className="flex flex-wrap items-center gap-3">
        <button
          type="submit"
          disabled={saveMut.isPending}
          className="mc-btn mc-btn-compact mc-btn-primary"
        >
          {saveMut.isPending ? 'Saving…' : 'Save Runtime Policy'}
        </button>
        {savedNotice && !isDirty && !localErr && !saveMut.error ? (
          <span className="mc-mono text-[11px]" style={{ color: 'var(--allow)' }}>
            [OK] {savedNotice}
          </span>
        ) : null}
        {localErr ? (
          <span className="mc-mono text-[11px]" style={{ color: 'var(--deny)' }} role="alert">
            [ERR] {localErr}
          </span>
        ) : null}
        {saveMut.error ? (
          <span className="mc-mono text-[11px]" style={{ color: 'var(--deny)' }} role="alert">
            [ERR] {saveMut.error.message}
          </span>
        ) : null}
      </div>
    </form>
  )
}

export interface NetworkDefaultsSectionProps {
  defaults: NetworkDefaultsView | undefined
  onSaved?: () => void
}

export function NetworkDefaultsSection({ defaults, onSaved }: NetworkDefaultsSectionProps) {
  const [savedNotice, setSavedNotice] = useState<string | null>(null)
  const formKey = defaults
    ? `${defaults.default_network_mode}:${defaults.egress_policy.allow_public_internet}:${defaults.egress_policy.allow_loopback_ports.join(',')}:${defaults.egress_policy.deny_cidrs.join(',')}`
    : 'loading'

  return (
    <section
      aria-label="Global runtime network policy"
      className="mb-5 border border-[var(--border)] bg-[var(--bg-subtle)] p-4"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="mc-mono text-xs font-medium tracking-wider text-[var(--text)] uppercase">
          Global Runtime Network Policy
        </span>
        {defaults ? (
          <span
            className="mc-mono border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 text-[11px]"
            style={{ color: networkModeTone(defaults.default_network_mode) }}
            data-testid="active-runtime-network-mode"
          >
            ACTIVE (WEB + MCP): {formatNetworkModeLabel(defaults.default_network_mode)}
          </span>
        ) : null}
      </div>
      {defaults ? (
        <NetworkDefaultsForm
          key={formKey}
          defaults={defaults}
          savedNotice={savedNotice}
          onDirtyEdit={() => setSavedNotice(null)}
          onSaved={(savedMode) => {
            setSavedNotice(
              `Saved "${formatNetworkModeLabel(savedMode)}" — active for all new Web & MCP sessions until restart`,
            )
            onSaved?.()
          }}
        />
      ) : (
        <p className="mc-mono mt-2 text-xs text-[var(--text-3)]">Loading runtime policy…</p>
      )}
    </section>
  )
}

interface SessionNetworkBodyProps {
  view: SessionNetworkView
  onClose: () => void
}

function SessionNetworkBody({ view, onClose }: SessionNetworkBodyProps) {
  const queryClient = useQueryClient()
  const policy = view.egress_policy
  const [allowPublic, setAllowPublic] = useState(policy?.allow_public_internet ?? true)
  const [portsText, setPortsText] = useState(() =>
    formatLoopbackPorts(policy?.allow_loopback_ports),
  )
  const [cidrsText, setCidrsText] = useState(() => formatDenyCidrs(policy?.deny_cidrs))
  const [localErr, setLocalErr] = useState<string | null>(null)
  const [saved, setSaved] = useState(false)

  const patchMut = useMutation({
    mutationFn: (input: Parameters<typeof updateSessionNetwork>[1]) =>
      updateSessionNetwork(view.session_id, input),
    onSuccess: async () => {
      setSaved(true)
      await queryClient.invalidateQueries({ queryKey: ['session-network', view.session_id] })
      await queryClient.invalidateQueries({ queryKey: ['sessions'] })
    },
  })

  const handleSubmit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    setLocalErr(null)
    setSaved(false)
    const parsedPorts = parseLoopbackPorts(portsText)
    if (parsedPorts.error) {
      setLocalErr(parsedPorts.error)
      return
    }
    const parsedCidrs = parseDenyCidrs(cidrsText)
    if (parsedCidrs.error) {
      setLocalErr(parsedCidrs.error)
      return
    }
    patchMut.mutate({
      egress_policy: {
        allow_public_internet: allowPublic,
        allow_loopback_ports: parsedPorts.ports,
        deny_cidrs: parsedCidrs.cidrs,
      },
    })
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border)] pb-2 text-xs">
        <span className="mc-mono text-[var(--text-2)]">{view.session_id}</span>
        <span
          className="mc-mono border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5"
          style={{ color: networkModeTone(view.network_mode) }}
        >
          {formatNetworkModeLabel(view.network_mode)}
        </span>
      </div>

      {view.mutable && policy ? (
        <form onSubmit={handleSubmit} className="space-y-3 text-xs text-[var(--text-2)]">
          <p className="mc-mono text-[11px] text-[var(--text-3)]">
            Hot-updates apply to subsequent new outbound proxy connections; already-established
            connections remain intact.
          </p>

          <Checkbox
            checked={allowPublic}
            onChange={(e) => setAllowPublic(e.currentTarget.checked)}
            label="Allow public internet egress"
          />

          <div className="grid gap-3 sm:grid-cols-2">
            <label className="flex flex-col gap-1">
              <span className="mc-mono text-[11px] text-[var(--text-3)] uppercase">
                Allowed loopback ports
              </span>
              <input
                value={portsText}
                onChange={(e) => setPortsText(e.currentTarget.value)}
                placeholder="e.g. 3000, 8080"
                className="mc-input mc-mono min-h-8 py-1 text-xs"
              />
            </label>
            <label className="flex flex-col gap-1">
              <span className="mc-mono text-[11px] text-[var(--text-3)] uppercase">
                Extra deny CIDRs
              </span>
              <input
                value={cidrsText}
                onChange={(e) => setCidrsText(e.currentTarget.value)}
                placeholder="e.g. 203.0.113.0/24"
                className="mc-input mc-mono min-h-8 py-1 text-xs"
              />
            </label>
          </div>

          <GuardrailsSummary
            builtinDenyCidrs={view.builtin_deny_cidrs}
            hostProtectedIps={view.host_protected_ips}
            protectedGatewayPort={view.protected_gateway_port}
          />

          {localErr ? (
            <p className="mc-mono text-[11px]" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {localErr}
            </p>
          ) : null}
          {patchMut.error ? (
            <p className="mc-mono text-[11px]" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {patchMut.error.message}
            </p>
          ) : null}
          {saved && !localErr && !patchMut.error ? (
            <p className="mc-mono text-[11px]" style={{ color: 'var(--allow)' }}>
              [OK] Session egress policy updated for new connections
            </p>
          ) : null}

          <div className="flex justify-end gap-2 pt-2">
            <button type="button" className="mc-btn mc-btn-compact" onClick={onClose}>
              Close
            </button>
            <button
              type="submit"
              disabled={patchMut.isPending}
              className="mc-btn mc-btn-compact mc-btn-primary"
            >
              {patchMut.isPending ? 'Updating…' : 'Update Policy'}
            </button>
          </div>
        </form>
      ) : (
        <div className="space-y-3 text-xs text-[var(--text-2)]">
          <p className="text-sm">
            This session is running in{' '}
            <strong className="mc-mono">{formatNetworkModeLabel(view.network_mode)}</strong> mode.
            Because Linux network namespaces and mount layouts are fixed at sandbox startup,
            <code className="mc-mono mx-1">network_mode</code> cannot be changed for an existing
            session.
          </p>
          <GuardrailsSummary
            builtinDenyCidrs={view.builtin_deny_cidrs}
            hostProtectedIps={view.host_protected_ips}
            protectedGatewayPort={view.protected_gateway_port}
          />
          <div className="flex justify-end pt-2">
            <button type="button" className="mc-btn mc-btn-compact" onClick={onClose}>
              Close
            </button>
          </div>
        </div>
      )}
    </div>
  )
}

export interface SessionNetworkModalProps {
  sessionId: string | null
  onClose: () => void
}

export function SessionNetworkModal({ sessionId, onClose }: SessionNetworkModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null)
  const titleId = useId()

  useEffect(() => {
    const dialog = dialogRef.current
    if (!dialog) return
    if (sessionId && !dialog.open) {
      dialog.showModal()
    } else if (!sessionId && dialog.open) {
      dialog.close()
    }
  }, [sessionId])

  const { data, isPending, error } = useQuery({
    queryKey: ['session-network', sessionId],
    queryFn: ({ signal }) => getSessionNetwork(sessionId ?? '', signal),
    enabled: Boolean(sessionId),
  })

  const bodyKey = data
    ? `${data.session_id}:${data.network_mode}:${data.mutable}:${data.egress_policy?.allow_public_internet ?? ''}:${data.egress_policy?.allow_loopback_ports.join(',') ?? ''}:${data.egress_policy?.deny_cidrs.join(',') ?? ''}`
    : 'none'

  return (
    <dialog
      ref={dialogRef}
      className="mc-dialog"
      aria-labelledby={titleId}
      onClose={onClose}
    >
      <div className="mc-dialog-head">
        <h2
          id={titleId}
          className="mc-mono text-xs font-medium tracking-wider text-[var(--text)] uppercase"
        >
          Session Network Policy
        </h2>
        <button
          type="button"
          className="mc-btn mc-btn-compact"
          onClick={onClose}
          aria-label="Close session network modal"
        >
          ×
        </button>
      </div>
      <div className="p-5">
        {isPending ? (
          <p className="mc-mono text-xs text-[var(--text-3)]">Loading session network…</p>
        ) : error ? (
          <div className="space-y-3">
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }} role="alert">
              [ERR] {error.message}
            </p>
            <div className="flex justify-end">
              <button type="button" className="mc-btn mc-btn-compact" onClick={onClose}>
                Close
              </button>
            </div>
          </div>
        ) : data ? (
          <SessionNetworkBody key={bodyKey} view={data} onClose={onClose} />
        ) : null}
      </div>
    </dialog>
  )
}
