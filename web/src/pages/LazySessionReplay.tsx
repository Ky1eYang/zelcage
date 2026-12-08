import { lazy, Suspense } from 'react'

// asciinema-player is loaded on demand per route (AGENTS.md §5).
const SessionReplay = lazy(() =>
  import('./SessionReplay.tsx').then((m) => ({ default: m.SessionReplay })),
)

export function LazySessionReplay() {
  return (
    <Suspense
      fallback={
        <div className="flex h-full items-center justify-center bg-[var(--bg)] p-6">
          <div className="mc-frame mc-frame-static px-8 py-6 text-center">
            <span className="mc-corner mc-corner-tl" aria-hidden="true" />
            <span className="mc-corner mc-corner-tr" aria-hidden="true" />
            <span className="mc-corner mc-corner-br" aria-hidden="true" />
            <span className="mc-corner mc-corner-bl" aria-hidden="true" />
            <p className="mc-mono text-xs tracking-wider text-[var(--text-2)] uppercase">
              Loading replay player…
            </p>
          </div>
        </div>
      }
    >
      <SessionReplay />
    </Suspense>
  )
}
