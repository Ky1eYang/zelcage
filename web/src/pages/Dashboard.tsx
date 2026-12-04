import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { Link } from 'react-router'
import {
  clearToken,
  createSession,
  deleteSession,
  getToken,
  listSessions,
  setToken,
  type CgroupStats,
} from '../lib/api.ts'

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

/** Session list with keyset pagination; polling interval ≥ 1s (AGENTS.md §5). */
export function Dashboard() {
  const queryClient = useQueryClient()
  const [cursors, setCursors] = useState<(string | null)[]>([null])
  const after = cursors[cursors.length - 1] ?? null
  const [hasToken, setHasToken] = useState(() => getToken() !== null)

  const { data, error, isPending } = useQuery({
    queryKey: ['sessions', after],
    queryFn: ({ signal }) => listSessions(after, signal),
    refetchInterval: 2000,
    placeholderData: keepPreviousData,
    enabled: hasToken,
  })

  const createMut = useMutation({
    mutationFn: createSession,
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ['sessions'] })
    },
  })

  const deleteMut = useMutation({
    mutationFn: deleteSession,
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ['sessions'] })
    },
  })

  if (!hasToken) {
    return (
      <form
        className="mx-auto mt-24 flex max-w-sm flex-col gap-3 rounded border border-slate-200 p-6 shadow-sm"
        action={(form) => {
          const token = form.get('token')
          if (typeof token === 'string' && token.length > 0) {
            setToken(token)
            setHasToken(true)
          }
        }}
      >
        <h1 className="text-xl font-semibold">zelcage</h1>
        <input
          name="token"
          type="password"
          placeholder="Gateway token"
          className="rounded border px-3 py-2"
        />
        <button className="rounded bg-slate-900 px-3 py-2 text-white">Sign in</button>
      </form>
    )
  }

  return (
    <main className="mx-auto max-w-6xl space-y-6 p-6">
      <header className="flex items-center justify-between">
        <div>
          <h1 className="text-2xl font-semibold">zelcage Sessions</h1>
          <p className="text-sm text-slate-500">Sandboxed Zellij instances & live cgroup metrics</p>
        </div>
        <button
          type="button"
          className="rounded border px-3 py-1 text-sm text-slate-600 hover:bg-slate-50"
          onClick={() => {
            clearToken()
            setHasToken(false)
          }}
        >
          Sign out
        </button>
      </header>

      <section className="rounded border border-slate-200 bg-slate-50 p-4">
        <h2 className="mb-3 text-sm font-semibold text-slate-700">Create Session</h2>
        <form
          className="grid grid-cols-1 gap-3 sm:grid-cols-6"
          action={(form) => {
            const workspace = String(form.get('workspace') ?? '').trim()
            const name = String(form.get('name') ?? '').trim()
            const cols = Number(form.get('cols') ?? 120)
            const rows = Number(form.get('rows') ?? 40)
            const memory = Number(form.get('memory_max_mb') ?? 2048)
            const cpu = Number(form.get('cpu_quota_percent') ?? 200)
            const tasks = Number(form.get('tasks_max') ?? 256)
            const networkEnabled = form.get('network_enabled') === 'on'
            if (!workspace) return
            createMut.mutate({
              workspace,
              ...(name ? { name } : {}),
              initial_cols: Number.isFinite(cols) ? cols : 120,
              initial_rows: Number.isFinite(rows) ? rows : 40,
              sandbox_policy: {
                memory_max_mb: Number.isFinite(memory) ? memory : 2048,
                cpu_quota_percent: Number.isFinite(cpu) ? cpu : 200,
                tasks_max: Number.isFinite(tasks) ? tasks : 256,
                network_enabled: networkEnabled,
              },
            })
          }}
        >
          <input
            name="workspace"
            required
            placeholder="/tmp/workspace"
            aria-label="Workspace"
            className="rounded border bg-white px-2.5 py-1.5 text-sm sm:col-span-2"
          />
          <input
            name="name"
            placeholder="Name (optional)"
            aria-label="Name"
            className="rounded border bg-white px-2.5 py-1.5 text-sm"
          />
          <input
            name="cols"
            type="number"
            defaultValue={120}
            min={40}
            max={300}
            aria-label="Cols"
            title="Initial columns"
            className="rounded border bg-white px-2.5 py-1.5 text-sm"
          />
          <input
            name="rows"
            type="number"
            defaultValue={40}
            min={12}
            max={120}
            aria-label="Rows"
            title="Initial rows"
            className="rounded border bg-white px-2.5 py-1.5 text-sm"
          />
          <button
            type="submit"
            disabled={createMut.isPending}
            className="rounded bg-slate-900 px-3 py-1.5 text-sm font-medium text-white disabled:opacity-50"
          >
            {createMut.isPending ? 'Creating…' : 'Create'}
          </button>
          <div className="flex flex-wrap items-center gap-4 text-xs text-slate-600 sm:col-span-6">
            <label className="flex items-center gap-1">
              Mem (MiB)
              <input
                name="memory_max_mb"
                type="number"
                defaultValue={2048}
                min={128}
                className="w-20 rounded border bg-white px-1.5 py-0.5"
              />
            </label>
            <label className="flex items-center gap-1">
              CPU %
              <input
                name="cpu_quota_percent"
                type="number"
                defaultValue={200}
                min={10}
                className="w-20 rounded border bg-white px-1.5 py-0.5"
              />
            </label>
            <label className="flex items-center gap-1">
              Tasks
              <input
                name="tasks_max"
                type="number"
                defaultValue={256}
                min={16}
                className="w-20 rounded border bg-white px-1.5 py-0.5"
              />
            </label>
            <label className="flex items-center gap-1.5">
              <input name="network_enabled" type="checkbox" />
              Enable network
            </label>
          </div>
        </form>
        {createMut.error && <p className="mt-2 text-sm text-red-600">{createMut.error.message}</p>}
      </section>

      {isPending && <p className="text-sm text-slate-500">Loading…</p>}
      {error && <p className="text-sm text-red-600">{error.message}</p>}
      {deleteMut.error && <p className="text-sm text-red-600">{deleteMut.error.message}</p>}

      <div className="overflow-x-auto rounded border border-slate-200">
        <table className="w-full text-left text-sm">
          <thead className="bg-slate-50 text-xs text-slate-600 uppercase">
            <tr className="border-b">
              <th className="px-3 py-2">Session</th>
              <th className="px-3 py-2">Name</th>
              <th className="px-3 py-2">Workspace</th>
              <th className="px-3 py-2">State</th>
              <th className="px-3 py-2">Memory</th>
              <th className="px-3 py-2">CPU Time</th>
              <th className="px-3 py-2">PIDs</th>
              <th className="px-3 py-2 text-right">Action</th>
            </tr>
          </thead>
          <tbody>
            {data?.items.length === 0 && (
              <tr>
                <td colSpan={8} className="px-3 py-6 text-center text-slate-400">
                  No active sessions
                </td>
              </tr>
            )}
            {data?.items.map((s) => (
              <tr
                key={s.session_id}
                data-session-id={s.session_id}
                className="border-b last:border-b-0"
              >
                <td className="px-3 py-2 font-mono">
                  <Link className="text-blue-700 underline" to={`/session/${s.session_id}`}>
                    {s.session_id.slice(0, 12)}
                  </Link>
                </td>
                <td className="px-3 py-2">{s.name ?? '—'}</td>
                <td className="px-3 py-2 font-mono text-xs">{s.workspace}</td>
                <td className="px-3 py-2">
                  <span className="rounded bg-slate-100 px-2 py-0.5 text-xs font-medium">
                    {s.state}
                  </span>
                </td>
                <td className="px-3 py-2 font-mono text-xs" data-testid="cell-memory">
                  {formatMem(s.stats)}
                </td>
                <td className="px-3 py-2 font-mono text-xs" data-testid="cell-cpu">
                  {formatCpu(s.stats)}
                </td>
                <td className="px-3 py-2 font-mono text-xs" data-testid="cell-pids">
                  {s.stats ? s.stats.pids_current : '—'}
                </td>
                <td className="px-3 py-2 text-right">
                  <button
                    type="button"
                    disabled={deleteMut.isPending}
                    className="rounded border border-red-200 px-2.5 py-1 text-xs text-red-700 hover:bg-red-50 disabled:opacity-40"
                    onClick={() => deleteMut.mutate(s.session_id)}
                  >
                    Destroy
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      <div className="flex gap-2">
        <button
          type="button"
          className="rounded border px-3 py-1 text-sm disabled:opacity-40"
          disabled={cursors.length <= 1}
          onClick={() => setCursors((c) => c.slice(0, -1))}
        >
          Prev
        </button>
        <button
          type="button"
          className="rounded border px-3 py-1 text-sm disabled:opacity-40"
          disabled={!data?.next_cursor}
          onClick={() => {
            const next = data?.next_cursor
            if (next) setCursors((c) => [...c, next])
          }}
        >
          Next
        </button>
      </div>
    </main>
  )
}
