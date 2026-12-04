import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useState } from 'react'
import { Link } from 'react-router'
import { getToken, listSessions, setToken } from '../lib/api.ts'

/** Session list with keyset pagination; polling interval ≥ 1s (AGENTS.md §5). */
export function Dashboard() {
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

  if (!hasToken) {
    return (
      <form
        className="mx-auto mt-24 flex max-w-sm flex-col gap-3"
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
    <main className="mx-auto max-w-5xl p-6">
      <h1 className="mb-4 text-2xl font-semibold">Sessions</h1>
      {isPending && <p>Loading…</p>}
      {error && <p className="text-red-600">{error.message}</p>}
      <table className="w-full text-left text-sm">
        <thead>
          <tr className="border-b">
            <th className="py-2">Session</th>
            <th>Name</th>
            <th>Workspace</th>
          </tr>
        </thead>
        <tbody>
          {data?.items.map((s) => (
            <tr key={s.session_id} className="border-b">
              <td className="py-2 font-mono">
                <Link className="text-blue-700 underline" to={`/session/${s.session_id}`}>
                  {s.session_id.slice(0, 12)}
                </Link>
              </td>
              <td>{s.name ?? '—'}</td>
              <td className="font-mono">{s.workspace}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <div className="mt-4 flex gap-2">
        <button
          className="rounded border px-3 py-1 disabled:opacity-40"
          disabled={cursors.length <= 1}
          onClick={() => setCursors((c) => c.slice(0, -1))}
        >
          Prev
        </button>
        <button
          className="rounded border px-3 py-1 disabled:opacity-40"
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
