import { lazy, Suspense } from 'react'

// xterm is large: load the terminal page on demand.
const SessionTerminal = lazy(() =>
  import('./SessionTerminal.tsx').then((m) => ({ default: m.SessionTerminal })),
)

export function LazySessionTerminal() {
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
              Loading terminal…
            </p>
          </div>
        </div>
      }
    >
      <SessionTerminal />
    </Suspense>
  )
}
