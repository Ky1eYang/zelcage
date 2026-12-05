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
  created_at_ms: number
  state: 'starting' | 'running' | 'closing'
  stats: CgroupStats | null
}

export interface SessionPage {
  items: SessionSummary[]
  next_cursor: string | null
}

export interface GatewayInfo {
  version: string
  auth_required: boolean
}

export async function getGatewayInfo(signal?: AbortSignal): Promise<GatewayInfo> {
  const res = await fetch('/api/info', signal ? { signal } : {})
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return (await res.json()) as GatewayInfo
}

export interface CreateSessionInput {
  name?: string
  workspace?: string
  initial_cols?: number
  initial_rows?: number
  sandbox_policy?: {
    memory_max_mb?: number
    cpu_quota_percent?: number
    tasks_max?: number
    network_enabled?: boolean
  }
}

export interface CreateSessionResponse {
  session_id: string
  tab_id: number
  pane_id: number
  workspace: string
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

/**
 * WebSocket auth via subprotocol (never in the URL, which may be logged).
 * The gateway accepts `zelcage.v1` + `bearer.<token>`.
 */
export function wsProtocols(): string[] {
  const token = getToken()
  return token ? ['zelcage.v1', `bearer.${token}`] : ['zelcage.v1']
}
