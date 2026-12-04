// Gateway API client. The token lives in sessionStorage only (cleared with the tab).

const TOKEN_KEY = 'zelcage.token'

export function getToken(): string | null {
  return sessionStorage.getItem(TOKEN_KEY)
}

export function setToken(token: string): void {
  sessionStorage.setItem(TOKEN_KEY, token)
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

export interface SessionSummary {
  session_id: string
  name: string | null
  workspace: string
  created_at_ms: number
}

export interface SessionPage {
  items: SessionSummary[]
  next_cursor: string | null
}

export function listSessions(after: string | null, signal?: AbortSignal): Promise<SessionPage> {
  const q = new URLSearchParams({ limit: '50' })
  if (after) q.set('after', after)
  return apiFetch<SessionPage>(`/api/sessions?${q.toString()}`, signal ? { signal } : {})
}

/**
 * WebSocket auth via subprotocol (never in the URL, which may be logged).
 * The gateway accepts `zelcage.v1` + `bearer.<token>`.
 */
export function wsProtocols(): string[] {
  const token = getToken()
  return token ? ['zelcage.v1', `bearer.${token}`] : ['zelcage.v1']
}
