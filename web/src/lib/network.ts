import type { NetworkMode } from './api.ts'

export const NETWORK_MODES: readonly { value: NetworkMode; label: string }[] = [
  { value: 'host', label: 'Host' },
  { value: 'restricted_egress', label: 'Restricted' },
  { value: 'disabled', label: 'Disabled' },
]

export function formatNetworkModeLabel(mode: NetworkMode): string {
  switch (mode) {
    case 'host':
      return 'Host'
    case 'restricted_egress':
      return 'Restricted'
    case 'disabled':
      return 'Disabled'
  }
}

export function networkModeTone(mode: NetworkMode): string {
  switch (mode) {
    case 'host':
      return 'var(--warn)'
    case 'restricted_egress':
      return 'var(--allow)'
    case 'disabled':
      return 'var(--text-2)'
  }
}

export function parseLoopbackPorts(raw: string): { ports: number[]; error: string | null } {
  const tokens = raw
    .split(/[,\s]+/)
    .map((s) => s.trim())
    .filter(Boolean)
  const ports: number[] = []
  for (const token of tokens) {
    const p = Number(token)
    if (!Number.isInteger(p) || p < 1 || p > 65535) {
      return { ports: [], error: `Invalid loopback port "${token}" (must be 1–65535).` }
    }
    if (!ports.includes(p)) {
      if (ports.length >= 64) {
        return { ports: [], error: 'At most 64 loopback ports allowed.' }
      }
      ports.push(p)
    }
  }
  return { ports, error: null }
}

export function parseDenyCidrs(raw: string): { cidrs: string[]; error: string | null } {
  const tokens = raw
    .split(/[,\n]+/)
    .map((s) => s.trim())
    .filter(Boolean)
  const cidrs: string[] = []
  for (const token of tokens) {
    if (!token.includes('/')) {
      return {
        cidrs: [],
        error: `Invalid CIDR "${token}" (expected IPv4/IPv6 CIDR like 203.0.113.0/24).`,
      }
    }
    if (!cidrs.includes(token)) {
      if (cidrs.length >= 64) {
        return { cidrs: [], error: 'At most 64 extra deny CIDRs allowed.' }
      }
      cidrs.push(token)
    }
  }
  return { cidrs, error: null }
}

export function formatLoopbackPorts(ports: readonly number[] | undefined): string {
  return ports && ports.length > 0 ? ports.join(', ') : ''
}

export function formatDenyCidrs(cidrs: readonly string[] | undefined): string {
  return cidrs && cidrs.length > 0 ? cidrs.join(', ') : ''
}
