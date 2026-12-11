import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef, useState } from 'react'
import {
  deleteWorkspace,
  downloadWorkspaceFile,
  formatBytes,
  getWorkspaceTree,
  listWorkspaces,
  previewWorkspaceFile,
  type WorkspaceStatus,
  type WorkspaceSummary,
} from '../lib/api.ts'
import { FrameReveal } from './BlueprintPrimitives.tsx'

function statusVisual(status: WorkspaceStatus): { label: string; color: string } {
  switch (status) {
    case 'running':
      return { label: 'RUNNING', color: 'var(--allow)' }
    case 'shared':
      return { label: 'SHARED', color: 'var(--accent)' }
    case 'idle':
      return { label: 'IDLE', color: 'var(--text-3)' }
  }
}

function formatModified(ms: number): string {
  if (!ms) return '—'
  try {
    return new Date(ms).toLocaleString()
  } catch {
    return '—'
  }
}

interface WorkspaceInspectorDialogProps {
  workspace: WorkspaceSummary | null
  onClose: () => void
}

function WorkspaceInspectorDialog({ workspace, onClose }: WorkspaceInspectorDialogProps) {
  const dialogRef = useRef<HTMLDialogElement | null>(null)
  const [relPath, setRelPath] = useState('')
  const [selectedFile, setSelectedFile] = useState<string | null>(null)
  const [downloadErr, setDownloadErr] = useState<string | null>(null)

  useEffect(() => {
    const dlg = dialogRef.current
    if (!dlg) return
    if (workspace) {
      if (!dlg.open) dlg.showModal()
    } else if (dlg.open) {
      dlg.close()
    }
  }, [workspace])

  const treeQuery = useQuery({
    queryKey: ['workspaces', workspace?.name, 'tree', relPath],
    queryFn: ({ signal }) => getWorkspaceTree(workspace!.name, relPath, signal),
    enabled: Boolean(workspace),
  })

  const previewQuery = useQuery({
    queryKey: ['workspaces', workspace?.name, 'file', selectedFile],
    queryFn: ({ signal }) => previewWorkspaceFile(workspace!.name, selectedFile!, signal),
    enabled: Boolean(workspace && selectedFile),
  })

  const crumbs = relPath ? relPath.split('/').filter(Boolean) : []

  const handleDownload = async (fileRel: string) => {
    if (!workspace) return
    setDownloadErr(null)
    try {
      await downloadWorkspaceFile(workspace.name, fileRel)
    } catch (err) {
      setDownloadErr(err instanceof Error ? err.message : String(err))
    }
  }

  return (
    <dialog
      ref={dialogRef}
      onClose={onClose}
      className="mc-dialog w-full max-w-4xl bg-[var(--bg)] p-0 text-[var(--text)]"
    >
      {workspace && (
        <div className="flex max-h-[82vh] flex-col">
          <div className="flex items-center justify-between gap-4 border-b border-[var(--border)] px-5 py-3.5">
            <div className="min-w-0">
              <p className="mc-mono text-[11px] tracking-wider text-[var(--text-3)] uppercase">
                Workspace Inspector · Read-Only
              </p>
              <h3 className="mc-mono truncate text-sm font-medium text-[var(--text)]">
                {workspace.name}
              </h3>
            </div>
            <button
              type="button"
              className="mc-btn mc-btn-ghost mc-mono text-xs"
              onClick={onClose}
            >
              [ Close ]
            </button>
          </div>

          <div className="flex flex-wrap items-center gap-1.5 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-5 py-2 text-xs">
            <button
              type="button"
              className="mc-mono text-[var(--accent)] hover:underline"
              onClick={() => {
                setRelPath('')
                setSelectedFile(null)
              }}
            >
              ~/
            </button>
            {crumbs.map((seg, idx) => {
              const pathTo = crumbs.slice(0, idx + 1).join('/')
              return (
                <span key={pathTo} className="mc-mono inline-flex items-center gap-1.5">
                  <span className="text-[var(--text-3)]">/</span>
                  <button
                    type="button"
                    className="text-[var(--text)] hover:underline"
                    onClick={() => {
                      setRelPath(pathTo)
                      setSelectedFile(null)
                    }}
                  >
                    {seg}
                  </button>
                </span>
              )
            })}
          </div>

          <div className="grid min-h-0 flex-1 grid-cols-1 divide-y divide-[var(--border)] overflow-hidden md:grid-cols-2 md:divide-x md:divide-y-0">
            <div className="mc-scroll overflow-y-auto p-3">
              {treeQuery.isLoading && (
                <p className="mc-mono p-2 text-xs text-[var(--text-3)]">Loading directory…</p>
              )}
              {treeQuery.error && (
                <p className="mc-mono p-2 text-xs" style={{ color: 'var(--deny)' }}>
                  {treeQuery.error instanceof Error
                    ? treeQuery.error.message
                    : String(treeQuery.error)}
                </p>
              )}
              {treeQuery.data && (
                <>
                  {treeQuery.data.entries.length === 0 ? (
                    <p className="mc-mono p-2 text-xs text-[var(--text-3)]">Empty directory.</p>
                  ) : (
                    <ul className="divide-y divide-[var(--border)]">
                      {treeQuery.data.entries.map((entry) => {
                        const isSelected = selectedFile === entry.rel_path
                        return (
                          <li
                            key={entry.rel_path}
                            className="flex items-center justify-between gap-2 py-1.5 text-xs"
                          >
                            <button
                              type="button"
                              className={`mc-mono min-w-0 flex-1 truncate text-left hover:underline ${
                                isSelected ? 'font-semibold text-[var(--accent)]' : 'text-[var(--text)]'
                              }`}
                              onClick={() => {
                                if (entry.is_dir) {
                                  setRelPath(entry.rel_path)
                                  setSelectedFile(null)
                                } else {
                                  setSelectedFile(entry.rel_path)
                                }
                              }}
                            >
                              {entry.is_dir ? `${entry.name}/` : entry.name}
                              {entry.is_symlink ? ' →' : ''}
                            </button>
                            <span className="mc-mono mc-tabular shrink-0 text-[11px] text-[var(--text-3)]">
                              {entry.is_dir ? 'DIR' : formatBytes(entry.size_bytes)}
                            </span>
                            {!entry.is_dir && (
                              <button
                                type="button"
                                className="mc-btn mc-btn-ghost mc-mono shrink-0 px-1.5 py-0.5 text-[11px]"
                                onClick={() => void handleDownload(entry.rel_path)}
                              >
                                DL
                              </button>
                            )}
                          </li>
                        )
                      })}
                    </ul>
                  )}
                  {treeQuery.data.truncated && (
                    <p className="mc-mono mt-2 text-[11px] text-[var(--text-3)]">
                      Showing first 200 entries (directory truncated).
                    </p>
                  )}
                </>
              )}
            </div>

            <div className="mc-scroll flex min-h-[240px] flex-col overflow-y-auto bg-[var(--bg-subtle)] p-4">
              {!selectedFile && (
                <p className="mc-mono text-xs text-[var(--text-3)]">
                  Select a file on the left to preview UTF-8 text (up to 256 KiB) or download it.
                </p>
              )}
              {downloadErr && (
                <p className="mc-mono mb-2 text-xs" style={{ color: 'var(--deny)' }}>
                  Download error: {downloadErr}
                </p>
              )}
              {selectedFile && previewQuery.isLoading && (
                <p className="mc-mono text-xs text-[var(--text-3)]">Loading preview…</p>
              )}
              {selectedFile && previewQuery.error && (
                <p className="mc-mono text-xs" style={{ color: 'var(--deny)' }}>
                  {previewQuery.error instanceof Error
                    ? previewQuery.error.message
                    : String(previewQuery.error)}
                </p>
              )}
              {selectedFile && previewQuery.data && (
                <div className="flex min-h-0 flex-1 flex-col gap-2">
                  <div className="flex items-center justify-between gap-2 border-b border-[var(--border)] pb-2">
                    <span className="mc-mono truncate text-xs text-[var(--text)]">
                      {previewQuery.data.rel_path} ({formatBytes(previewQuery.data.size_bytes)})
                    </span>
                    <button
                      type="button"
                      className="mc-btn mc-btn-ghost mc-mono shrink-0 text-xs"
                      onClick={() => void handleDownload(previewQuery.data.rel_path)}
                    >
                      [ Download ]
                    </button>
                  </div>
                  {previewQuery.data.is_binary ? (
                    <p className="mc-mono text-xs text-[var(--text-3)]">
                      Binary file ({formatBytes(previewQuery.data.size_bytes)}). Use Download to
                      inspect locally.
                    </p>
                  ) : (
                    <>
                      <pre className="mc-mono flex-1 overflow-auto whitespace-pre-wrap break-all text-xs leading-relaxed text-[var(--text)]">
                        {previewQuery.data.content ?? ''}
                      </pre>
                      {previewQuery.data.truncated && (
                        <p className="mc-mono text-[11px] text-[var(--text-3)]">
                          Preview truncated at 256 KiB. Download to view full file.
                        </p>
                      )}
                    </>
                  )}
                </div>
              )}
            </div>
          </div>
        </div>
      )}
    </dialog>
  )
}

export function WorkspacesSection() {
  const qc = useQueryClient()
  const [inspectTarget, setInspectTarget] = useState<WorkspaceSummary | null>(null)
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null)

  const wsQuery = useQuery({
    queryKey: ['workspaces'],
    queryFn: ({ signal }) => listWorkspaces(signal),
    refetchInterval: 5_000,
  })

  const deleteMut = useMutation({
    mutationFn: deleteWorkspace,
    onSuccess: (_data, deletedName) => {
      setConfirmDelete(null)
      if (inspectTarget?.name === deletedName) setInspectTarget(null)
      void qc.invalidateQueries({ queryKey: ['workspaces'] })
    },
  })

  const workspaces = wsQuery.data ?? []

  return (
    <>
      <FrameReveal id="workspaces" label="FRAME 03 · WORKSPACES" delayMs={200} innerClassName="p-5 sm:p-6">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <p className="mc-mono text-[11px] tracking-widest text-[var(--text-3)] uppercase">
              03 // Session Workspaces &amp; Shared Output
            </p>
            <h2 className="mt-0.5 text-lg font-semibold text-[var(--text)]">
              Workspaces ({workspaces.length})
            </h2>
            <p className="mt-0.5 text-xs text-[var(--text-2)]">
              Inspect files or explicitly delete idle workspace directories after destroying sessions.
            </p>
          </div>
          <button
            type="button"
            className="mc-btn mc-btn-ghost mc-mono text-xs"
            onClick={() => void wsQuery.refetch()}
          >
            [ Refresh ]
          </button>
        </div>

        {wsQuery.error && (
          <p className="mc-mono mt-3 text-xs" style={{ color: 'var(--deny)' }} role="alert">
            [ERR] {wsQuery.error instanceof Error ? wsQuery.error.message : String(wsQuery.error)}
          </p>
        )}
        {deleteMut.error && (
          <p className="mc-mono mt-3 text-xs" style={{ color: 'var(--deny)' }} role="alert">
            {deleteMut.error instanceof Error ? deleteMut.error.message : String(deleteMut.error)}
          </p>
        )}

        <div className="mt-4 overflow-x-auto">
          {workspaces.length === 0 ? (
            <p className="mc-mono py-6 text-center text-xs text-[var(--text-3)]">
              No workspace directories found under workspace root yet.
            </p>
          ) : (
            <table className="mc-table w-full text-left text-xs">
              <thead>
                <tr className="mc-mono border-b border-[var(--border)] text-[11px] text-[var(--text-3)] uppercase">
                  <th className="py-2 pr-3 font-medium">Directory</th>
                  <th className="py-2 pr-3 font-medium">Status</th>
                  <th className="py-2 pr-3 font-medium">Size</th>
                  <th className="py-2 pr-3 font-medium">Entries</th>
                  <th className="py-2 pr-3 font-medium">Modified</th>
                  <th className="py-2 text-right font-medium">Actions</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--border)]">
                {workspaces.map((ws) => {
                  const visual = statusVisual(ws.status)
                  const isProtected =
                    ws.status === 'running' || ws.status === 'shared' || ws.active_sessions > 0
                  const isConfirming = confirmDelete === ws.name
                  return (
                    <tr key={ws.name}>
                      <td className="mc-mono py-2.5 pr-3 font-medium text-[var(--text)]">
                        <div>{ws.name}</div>
                        <div className="text-[11px] font-normal text-[var(--text-3)]">{ws.path}</div>
                      </td>
                      <td className="mc-mono py-2.5 pr-3">
                        <span style={{ color: visual.color }}>
                          {visual.label}
                          {ws.active_sessions > 0 ? ` (${ws.active_sessions})` : ''}
                        </span>
                      </td>
                      <td className="mc-mono mc-tabular py-2.5 pr-3 text-[var(--text-2)]">
                        {ws.size_truncated ? `>= ${formatBytes(ws.size_bytes)}` : formatBytes(ws.size_bytes)}
                      </td>
                      <td className="mc-mono mc-tabular py-2.5 pr-3 text-[var(--text-2)]">
                        {ws.size_truncated ? `>= ${ws.entry_count}` : ws.entry_count}
                      </td>
                      <td className="mc-mono py-2.5 pr-3 text-[var(--text-3)]">
                        {formatModified(ws.modified_at_ms)}
                      </td>
                      <td className="py-2.5 text-right">
                        <div className="inline-flex items-center justify-end gap-1.5">
                          <button
                            type="button"
                            className="mc-btn mc-btn-ghost mc-mono text-xs"
                            onClick={() => setInspectTarget(ws)}
                          >
                            [ Inspect ]
                          </button>
                          {isConfirming ? (
                            <>
                              <button
                                type="button"
                                disabled={deleteMut.isPending}
                                className="mc-btn mc-mono text-xs"
                                style={{ color: 'var(--deny)', borderColor: 'var(--deny)' }}
                                onClick={() => deleteMut.mutate(ws.name)}
                              >
                                [ Confirm Delete ]
                              </button>
                              <button
                                type="button"
                                className="mc-btn mc-btn-ghost mc-mono text-xs"
                                onClick={() => setConfirmDelete(null)}
                              >
                                [ Cancel ]
                              </button>
                            </>
                          ) : (
                            <button
                              type="button"
                              disabled={isProtected}
                              title={
                                isProtected
                                  ? 'Cannot delete while active or configured as shared output directory'
                                  : 'Delete workspace directory from disk'
                              }
                              className="mc-btn mc-btn-ghost mc-mono text-xs disabled:opacity-40"
                              onClick={() => setConfirmDelete(ws.name)}
                            >
                              [ Delete ]
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          )}
        </div>
      </FrameReveal>

      <WorkspaceInspectorDialog
        key={inspectTarget?.name ?? 'closed'}
        workspace={inspectTarget}
        onClose={() => setInspectTarget(null)}
      />
    </>
  )
}
