import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import {
  getEnvironmentSettings,
  updateEnvironmentSettings,
  type EnvironmentDefaultsView,
} from '../lib/api.ts'
import { Checkbox, StableLabel } from './BlueprintPrimitives.tsx'

const SAVE_LABELS = ['Save Env Defaults', 'Saving…'] as const

function parsePathLines(raw: string): string[] {
  return raw
    .split(/[\n,]/)
    .map((s) => s.trim())
    .filter((s) => s.length > 0)
}

interface EnvEditorDraft {
  pathsText: string
  sharedEnabled: boolean
  sharedDir: string
}

function draftFromView(v: EnvironmentDefaultsView): EnvEditorDraft {
  return {
    pathsText: v.extra_paths.join('\n'),
    sharedEnabled: v.shared_dir_enabled,
    sharedDir: v.shared_dir,
  }
}

export function EnvironmentDefaultsSection() {
  const qc = useQueryClient()
  const [open, setOpen] = useState(false)
  const [draft, setDraft] = useState<EnvEditorDraft | null>(null)
  const [notice, setNotice] = useState<string | null>(null)

  const envQuery = useQuery({
    queryKey: ['settings', 'environment'],
    queryFn: ({ signal }) => getEnvironmentSettings(signal),
    staleTime: 10_000,
  })

  const saveMut = useMutation({
    mutationFn: updateEnvironmentSettings,
    onSuccess: (updated) => {
      qc.setQueryData(['settings', 'environment'], updated)
      setDraft(draftFromView(updated))
      setNotice('Runtime environment defaults updated (applies to new sessions; resets on restart).')
    },
  })

  const current = envQuery.data
  const activeDraft: EnvEditorDraft = draft ?? (current ? draftFromView(current) : {
    pathsText: '',
    sharedEnabled: false,
    sharedDir: '',
  })

  const handleToggleOpen = () => {
    const next = !open
    setOpen(next)
    if (next && current) {
      setDraft(draftFromView(current))
      setNotice(null)
    }
  }

  const handleSave = (e: React.FormEvent) => {
    e.preventDefault()
    setNotice(null)
    const extra_paths = parsePathLines(activeDraft.pathsText)
    const trimmedShared = activeDraft.sharedDir.trim()
    saveMut.mutate({
      extra_paths,
      shared_dir_enabled: activeDraft.sharedEnabled,
      ...(trimmedShared ? { shared_dir: trimmedShared } : {}),
    })
  }

  return (
    <div className="border-t border-[var(--border)] pt-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2.5 text-xs">
          <span className="mc-mono tracking-wider text-[var(--text-3)] uppercase">
            Environment Defaults
          </span>
          {current && (
            <>
              <span className="mc-mono text-[var(--text-2)]">
                PATH +{current.extra_paths.length}
              </span>
              <span className="text-[var(--text-3)]">·</span>
              <span className="mc-mono text-[var(--text-2)]">
                {current.shared_dir_enabled ? `/shared ON` : `/shared OFF`}
              </span>
            </>
          )}
        </div>
        <button
          type="button"
          className="mc-btn mc-btn-ghost mc-mono text-xs"
          onClick={handleToggleOpen}
        >
          {open ? '[ Hide Env ]' : '[ Configure PATH & Shared Dir ]'}
        </button>
      </div>

      {open && (
        <form onSubmit={handleSave} className="mt-4 space-y-4 bg-[var(--bg-subtle)] p-4">
          <p className="text-xs text-[var(--text-2)]">
            Runtime-only defaults for new sessions (in-memory; resets to CLI flags on restart).
            Inside each sandbox, <code className="mc-mono">~</code> (<code className="mc-mono">$HOME</code>)
            binds directly to the session&apos;s isolated workspace.
          </p>

          <div className="space-y-1.5">
            <label
              htmlFor="env-extra-paths"
              className="mc-mono block text-[11px] tracking-wider text-[var(--text-3)] uppercase"
            >
              Extra Read-Only PATH Directories (one per line or comma-separated, max 16)
            </label>
            <textarea
              id="env-extra-paths"
              rows={3}
              value={activeDraft.pathsText}
              onChange={(e) => setDraft({ ...activeDraft, pathsText: e.target.value })}
              placeholder={'/home/user/.local/share/pnpm\n/home/user/.nvm/versions/node/v22.0.0/bin\n/home/user/.cargo/bin'}
              className="mc-input mc-mono w-full text-xs"
            />
            <p className="text-[11px] text-[var(--text-3)]">
              Mounted read-only into sandboxes and prepended to <code className="mc-mono">PATH</code>.
              Sensitive host paths (<code className="mc-mono">~/.ssh</code>, <code className="mc-mono">~/.aws</code>,
              system roots) are always blocked.
            </p>
          </div>

          <div className="space-y-2 border-t border-[var(--border)] pt-3">
            <Checkbox
              checked={activeDraft.sharedEnabled}
              onChange={(e) => setDraft({ ...activeDraft, sharedEnabled: e.target.checked })}
              label="Mount shared read-write output directory at /shared ($ZELCAGE_SHARED)"
            />
            <div className="space-y-1">
              <label
                htmlFor="env-shared-dir"
                className="mc-mono block text-[11px] tracking-wider text-[var(--text-3)] uppercase"
              >
                Shared Host Directory
              </label>
              <input
                id="env-shared-dir"
                type="text"
                value={activeDraft.sharedDir}
                onChange={(e) => setDraft({ ...activeDraft, sharedDir: e.target.value })}
                placeholder="~/.zelcage/shared"
                className="mc-input mc-mono w-full text-xs"
              />
              <p className="text-[11px] text-[var(--text-3)]">
                Shared across sessions as a read-write output area (<code className="mc-mono">/shared</code>,
                with <code className="mc-mono">/shared/bin</code> added to <code className="mc-mono">PATH</code>).
              </p>
            </div>
          </div>

          {saveMut.error && (
            <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }}>
              {saveMut.error instanceof Error ? saveMut.error.message : String(saveMut.error)}
            </p>
          )}
          {notice && (
            <p className="mc-mono text-xs" style={{ color: 'var(--allow)' }}>
              {notice}
            </p>
          )}

          <div className="flex justify-end gap-2">
            <button
              type="submit"
              disabled={!current || saveMut.isPending}
              className="mc-btn mc-btn-primary mc-mono text-xs disabled:opacity-40"
            >
              <StableLabel
                active={saveMut.isPending ? 'Saving…' : 'Save Env Defaults'}
                options={SAVE_LABELS}
              />
            </button>
          </div>
        </form>
      )}
    </div>
  )
}
