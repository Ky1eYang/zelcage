// Gateway API client. The token lives in sessionStorage only (cleared with the tab).

const TOKEN_KEY = 'zelcage.token'

export function getToken(): string | null {
  return sessionStorage.getItem(TOKEN_KEY)
}

export function setToken(token: string): void {
  sessionStorage.setItem(TOKEN_KEY, token)
}

export function clearToken(): void {
  sessionStorage.removeItem(TOKEN_KEY)
}

export class ApiError extends Error {
  readonly status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

export async function apiFetch<T>(path: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers)
  const token = getToken()
  if (token) headers.set('Authorization', `Bearer ${token}`)
  if (init.body) headers.set('Content-Type', 'application/json')
  const res = await fetch(path, { ...init, headers })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return (await res.json()) as T
}

export interface CgroupStats {
  memory_current: number
  memory_max: number | null
  cpu_usage_usec: number
  pids_current: number
}

export interface SessionSummary {
  session_id: string
  name: string | null
  workspace: string
  initial_cols: number
  initial_rows: number
  network_mode: NetworkMode
  created_at_ms: number
  state: 'starting' | 'running' | 'closing'
  stats: CgroupStats | null
}

export interface SessionPage {
  items: SessionSummary[]
  next_cursor: string | null
}

export type NetworkMode = 'host' | 'restricted_egress' | 'disabled'

export interface EgressPolicy {
  allow_public_internet?: boolean
  allow_loopback_ports?: number[]
  deny_cidrs?: string[]
}

export interface GatewayInfo {
  version: string
  auth_required: boolean
  gif_export_available?: boolean
  default_network_mode?: NetworkMode
  default_encoding?: string
}

export async function getGatewayInfo(signal?: AbortSignal): Promise<GatewayInfo> {
  const res = await fetch('/api/info', signal ? { signal } : {})
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return (await res.json()) as GatewayInfo
}

export interface NetworkDefaultsView {
  default_network_mode: NetworkMode
  egress_policy: {
    allow_public_internet: boolean
    allow_loopback_ports: number[]
    deny_cidrs: string[]
  }
  builtin_deny_cidrs: string[]
  host_protected_ips: string[]
  protected_gateway_port?: number | null
}

export interface UpdateNetworkDefaultsInput {
  default_network_mode: NetworkMode
  egress_policy: {
    allow_public_internet: boolean
    allow_loopback_ports: number[]
    deny_cidrs: string[]
  }
}

export interface SessionNetworkView {
  session_id: string
  network_mode: NetworkMode
  mutable: boolean
  egress_policy?: {
    allow_public_internet: boolean
    allow_loopback_ports: number[]
    deny_cidrs: string[]
  } | null
  builtin_deny_cidrs: string[]
  host_protected_ips: string[]
  protected_gateway_port?: number | null
}

export interface UpdateSessionNetworkInput {
  egress_policy: {
    allow_public_internet: boolean
    allow_loopback_ports: number[]
    deny_cidrs: string[]
  }
}

export function getNetworkSettings(signal?: AbortSignal): Promise<NetworkDefaultsView> {
  return apiFetch<NetworkDefaultsView>('/api/settings/network', signal ? { signal } : {})
}

export function updateNetworkSettings(
  input: UpdateNetworkDefaultsInput,
): Promise<NetworkDefaultsView> {
  return apiFetch<NetworkDefaultsView>('/api/settings/network', {
    method: 'PUT',
    body: JSON.stringify(input),
  })
}

export function getSessionNetwork(
  sessionId: string,
  signal?: AbortSignal,
): Promise<SessionNetworkView> {
  return apiFetch<SessionNetworkView>(
    `/api/sessions/${encodeURIComponent(sessionId)}/network`,
    signal ? { signal } : {},
  )
}

export function updateSessionNetwork(
  sessionId: string,
  input: UpdateSessionNetworkInput,
): Promise<SessionNetworkView> {
  return apiFetch<SessionNetworkView>(`/api/sessions/${encodeURIComponent(sessionId)}/network`, {
    method: 'PATCH',
    body: JSON.stringify(input),
  })
}

export interface EnvironmentDefaultsView {
  extra_paths: string[]
  shared_dir_enabled: boolean
  shared_dir: string
  shared_dir_mount: string
}

export interface UpdateEnvironmentDefaultsInput {
  extra_paths: string[]
  shared_dir_enabled: boolean
  shared_dir?: string
}

export function getEnvironmentSettings(signal?: AbortSignal): Promise<EnvironmentDefaultsView> {
  return apiFetch<EnvironmentDefaultsView>('/api/settings/environment', signal ? { signal } : {})
}

export function updateEnvironmentSettings(
  input: UpdateEnvironmentDefaultsInput,
): Promise<EnvironmentDefaultsView> {
  return apiFetch<EnvironmentDefaultsView>('/api/settings/environment', {
    method: 'PUT',
    body: JSON.stringify(input),
  })
}

export type WorkspaceStatus = 'running' | 'shared' | 'idle'

export interface WorkspaceSummary {
  name: string
  path: string
  status: WorkspaceStatus
  active_sessions: number
  size_bytes: number
  size_truncated: boolean
  entry_count: number
  modified_at_ms: number
}

export interface WorkspaceEntry {
  name: string
  rel_path: string
  is_dir: boolean
  is_symlink: boolean
  size_bytes: number
  modified_at_ms: number
}

export interface WorkspaceTreeResponse {
  workspace: string
  rel_path: string
  entries: WorkspaceEntry[]
  truncated: boolean
}

export interface WorkspaceFilePreview {
  workspace: string
  rel_path: string
  size_bytes: number
  is_binary: boolean
  truncated: boolean
  content?: string | null
}

export function listWorkspaces(signal?: AbortSignal): Promise<WorkspaceSummary[]> {
  return apiFetch<WorkspaceSummary[]>('/api/workspaces', signal ? { signal } : {})
}

export function getWorkspaceTree(
  name: string,
  relPath = '',
  signal?: AbortSignal,
): Promise<WorkspaceTreeResponse> {
  const qs = relPath ? `?path=${encodeURIComponent(relPath)}` : ''
  return apiFetch<WorkspaceTreeResponse>(
    `/api/workspaces/${encodeURIComponent(name)}/tree${qs}`,
    signal ? { signal } : {},
  )
}

export function previewWorkspaceFile(
  name: string,
  relPath: string,
  signal?: AbortSignal,
): Promise<WorkspaceFilePreview> {
  return apiFetch<WorkspaceFilePreview>(
    `/api/workspaces/${encodeURIComponent(name)}/file?path=${encodeURIComponent(relPath)}`,
    signal ? { signal } : {},
  )
}

export async function downloadWorkspaceFile(name: string, relPath: string): Promise<void> {
  const headers = new Headers()
  const token = getToken()
  if (token) headers.set('Authorization', `Bearer ${token}`)
  const res = await fetch(
    `/api/workspaces/${encodeURIComponent(name)}/download?path=${encodeURIComponent(relPath)}`,
    { headers },
  )
  if (!res.ok) throw new ApiError(res.status, await res.text())
  const blob = await res.blob()
  const filename = relPath.split('/').pop() || 'download'
  const url = URL.createObjectURL(blob)
  try {
    const a = document.createElement('a')
    a.href = url
    a.download = filename
    document.body.appendChild(a)
    a.click()
    a.remove()
  } finally {
    URL.revokeObjectURL(url)
  }
}

export async function deleteWorkspace(name: string): Promise<void> {
  const headers = new Headers()
  const token = getToken()
  if (token) headers.set('Authorization', `Bearer ${token}`)
  const res = await fetch(`/api/workspaces/${encodeURIComponent(name)}`, {
    method: 'DELETE',
    headers,
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

export interface CreateSessionInput {
  name?: string
  workspace?: string
  initial_cols?: number
  initial_rows?: number
  encoding?: string
  sandbox_policy?: {
    memory_max_mb?: number
    cpu_quota_percent?: number
    tasks_max?: number
    network_enabled?: boolean
    network_mode?: NetworkMode
    egress_policy?: EgressPolicy
    extra_paths?: string[]
    shared_dir_enabled?: boolean
  }
  record?: boolean
}

export interface CreateSessionResponse {
  session_id: string
  tab_id: number
  pane_id: number
  workspace: string
  network_mode: NetworkMode
}

export function listSessions(after: string | null, signal?: AbortSignal): Promise<SessionPage> {
  const q = new URLSearchParams({ limit: '50' })
  if (after) q.set('after', after)
  return apiFetch<SessionPage>(`/api/sessions?${q.toString()}`, signal ? { signal } : {})
}

export function createSession(input: CreateSessionInput): Promise<CreateSessionResponse> {
  return apiFetch<CreateSessionResponse>('/api/sessions', {
    method: 'POST',
    body: JSON.stringify(input),
  })
}

export function deleteSession(sessionId: string): Promise<{ session_id: string; closed: boolean }> {
  return apiFetch(`/api/sessions/${encodeURIComponent(sessionId)}`, {
    method: 'DELETE',
  })
}

export type RecordingStatus = 'recording' | 'completed' | 'truncated' | 'failed'

export interface RecordingSummary {
  session_id: string
  name: string | null
  workspace: string
  status: RecordingStatus
  initial_cols: number
  initial_rows: number
  max_cols: number
  max_rows: number
  size_bytes: number
  duration_ms: number
  created_at_ms: number
  ended_at_ms: number | null
  truncated: boolean
}

export interface RecordingPage {
  items: RecordingSummary[]
  next_cursor: string | null
}

export interface GifExportRequest {
  clear_on_shrink?: boolean
  idle_time_limit?: number
  font_family?: string
  font_size?: number
  speed?: number
}

export function listRecordings(
  before: string | null,
  signal?: AbortSignal,
): Promise<RecordingPage> {
  const q = new URLSearchParams({ limit: '50' })
  if (before) q.set('before', before)
  return apiFetch<RecordingPage>(`/api/recordings?${q.toString()}`, signal ? { signal } : {})
}

export function getRecording(sessionId: string, signal?: AbortSignal): Promise<RecordingSummary> {
  return apiFetch<RecordingSummary>(
    `/api/recordings/${encodeURIComponent(sessionId)}`,
    signal ? { signal } : {},
  )
}

export async function fetchRecordingCast(sessionId: string, signal?: AbortSignal): Promise<string> {
  const headers = new Headers()
  const token = getToken()
  if (token) headers.set('Authorization', `Bearer ${token}`)
  const res = await fetch(`/api/recordings/${encodeURIComponent(sessionId)}/cast`, {
    headers,
    ...(signal ? { signal } : {}),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return await res.text()
}

export async function exportRecordingGif(
  sessionId: string,
  req: GifExportRequest,
  signal?: AbortSignal,
): Promise<{ blob: Blob; maxCols: number | null; maxRows: number | null }> {
  const headers = new Headers({ 'Content-Type': 'application/json' })
  const token = getToken()
  if (token) headers.set('Authorization', `Bearer ${token}`)
  const res = await fetch(`/api/recordings/${encodeURIComponent(sessionId)}/gif`, {
    method: 'POST',
    headers,
    body: JSON.stringify(req),
    ...(signal ? { signal } : {}),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  const colsRaw = res.headers.get('x-cast-max-cols')
  const rowsRaw = res.headers.get('x-cast-max-rows')
  return {
    blob: await res.blob(),
    maxCols: colsRaw ? Number(colsRaw) : null,
    maxRows: rowsRaw ? Number(rowsRaw) : null,
  }
}

export async function deleteRecording(sessionId: string): Promise<void> {
  const headers = new Headers()
  const token = getToken()
  if (token) headers.set('Authorization', `Bearer ${token}`)
  const res = await fetch(`/api/recordings/${encodeURIComponent(sessionId)}`, {
    method: 'DELETE',
    headers,
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

/**
 * WebSocket auth via subprotocol (never in the URL, which may be logged).
 * The gateway accepts `zelcage.v1` + `bearer.<token>`.
 */
export function wsProtocols(): string[] {
  const token = getToken()
  return token ? ['zelcage.v1', `bearer.${token}`] : ['zelcage.v1']
}

export function formatDuration(ms: number): string {
  const totalSec = Math.floor(ms / 1000)
  const mins = Math.floor(totalSec / 60)
  const secs = totalSec % 60
  return mins > 0 ? `${mins}m ${String(secs).padStart(2, '0')}s` : `${secs}s`
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`
}
