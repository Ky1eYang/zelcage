import { lazy, Suspense } from 'react'

// xterm is large: load the terminal page on demand.
const SessionTerminal = lazy(() =>
  import('./SessionTerminal.tsx').then((m) => ({ default: m.SessionTerminal })),
)

export function LazySessionTerminal() {
  return (
    <Suspense fallback={<p className="p-4">Loading terminal…</p>}>
      <SessionTerminal />
    </Suspense>
  )
}
