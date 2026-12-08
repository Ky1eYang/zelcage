import type { ITheme } from '@xterm/xterm'
import { useSyncExternalStore } from 'react'

export type ThemePreference = 'light' | 'dark' | 'system'
export type ResolvedTheme = 'light' | 'dark'

const THEME_STORAGE_KEY = 'zelcage.theme'
const DARK_QUERY = '(prefers-color-scheme: dark)'

type Listener = () => void
const listeners = new Set<Listener>()

let currentPref: ThemePreference = readStoredPreference()
let mediaWatcherAttached = false

function readStoredPreference(): ThemePreference {
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY)
    if (raw === 'light' || raw === 'dark' || raw === 'system') return raw
  } catch {
    // Ignore storage access errors in restricted contexts.
  }
  return 'light'
}

function resolveTheme(pref: ThemePreference): ResolvedTheme {
  if (pref === 'light' || pref === 'dark') return pref
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    return window.matchMedia(DARK_QUERY).matches ? 'dark' : 'light'
  }
  return 'light'
}

function applyResolvedTheme(resolved: ResolvedTheme, mode: ThemePreference): void {
  if (typeof document === 'undefined') return
  document.documentElement.dataset.theme = resolved
  document.documentElement.dataset.themeMode = mode
  // Inline style wins over the stylesheet so form controls and scrollbars follow
  // the resolved scheme even when the stored preference is `system`.
  document.documentElement.style.colorScheme = resolved
  const meta = document.querySelector('meta[name="color-scheme"]')
  if (meta) meta.setAttribute('content', resolved)
}

function emitChange(): void {
  for (const listener of listeners) listener()
}

function ensureMediaWatcher(): void {
  if (mediaWatcherAttached || typeof window === 'undefined') return
  mediaWatcherAttached = true
  if (typeof window.matchMedia === 'function') {
    const mq = window.matchMedia(DARK_QUERY)
    const onChange = () => {
      if (currentPref === 'system') {
        applyResolvedTheme(resolveTheme('system'), currentPref)
        emitChange()
      }
    }
    mq.addEventListener('change', onChange)
  }
  // Another tab can change the stored preference. Do not clear a stored pin
  // just because it happens to match the OS scheme.
  window.addEventListener('storage', (event) => {
    if (event.key !== THEME_STORAGE_KEY) return
    const raw = event.newValue
    const next: ThemePreference =
      raw === 'light' || raw === 'dark' || raw === 'system' ? raw : 'light'
    currentPref = next
    applyResolvedTheme(resolveTheme(currentPref), currentPref)
    emitChange()
  })
}

if (typeof document !== 'undefined') {
  applyResolvedTheme(resolveTheme(currentPref), currentPref)
}

export function setThemePreference(next: ThemePreference): void {
  currentPref = next
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, next)
  } catch {
    // Ignore storage write errors.
  }
  applyResolvedTheme(resolveTheme(next), next)
  emitChange()
}

export function cycleThemePreference(): void {
  const order: readonly ThemePreference[] = ['light', 'dark', 'system']
  const idx = order.indexOf(currentPref)
  const next = order[(idx + 1) % order.length] ?? 'light'
  setThemePreference(next)
}

function subscribe(listener: Listener): () => void {
  ensureMediaWatcher()
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function getPreferenceSnapshot(): ThemePreference {
  return currentPref
}

function getResolvedSnapshot(): ResolvedTheme {
  return resolveTheme(currentPref)
}

export function useTheme(): {
  preference: ThemePreference
  resolved: ResolvedTheme
  setPreference: (next: ThemePreference) => void
  cyclePreference: () => void
} {
  const preference = useSyncExternalStore<ThemePreference>(
    subscribe,
    getPreferenceSnapshot,
    () => 'light',
  )
  const resolved = useSyncExternalStore<ResolvedTheme>(
    subscribe,
    getResolvedSnapshot,
    () => 'light',
  )
  return {
    preference,
    resolved,
    setPreference: setThemePreference,
    cyclePreference: cycleThemePreference,
  }
}

export const XTERM_THEMES: Record<ResolvedTheme, ITheme> = {
  light: {
    background: '#fbfaf6',
    foreground: '#1a1916',
    cursor: '#c84b31',
    cursorAccent: '#fbfaf6',
    selectionBackground: 'rgba(200, 75, 49, 0.18)',
    selectionForeground: '#1a1916',
    black: '#1a1916',
    red: '#b91c1c',
    green: '#15803d',
    yellow: '#b45309',
    blue: '#1d4ed8',
    magenta: '#7e22ce',
    cyan: '#0f766e',
    white: '#e7e3d8',
    brightBlack: '#736d62',
    brightRed: '#c84b31',
    brightGreen: '#16a34a',
    brightYellow: '#d97706',
    brightBlue: '#2563eb',
    brightMagenta: '#9333ea',
    brightCyan: '#0d9488',
    brightWhite: '#fbfaf6',
  },
  dark: {
    background: '#09090b',
    foreground: '#f4f4f5',
    cursor: '#ffffff',
    cursorAccent: '#09090b',
    selectionBackground: 'rgba(255, 255, 255, 0.18)',
    selectionForeground: '#ffffff',
    black: '#18181b',
    red: '#f87171',
    green: '#4ade80',
    yellow: '#fbbf24',
    blue: '#60a5fa',
    magenta: '#c084fc',
    cyan: '#2dd4bf',
    white: '#e4e4e7',
    brightBlack: '#71717a',
    brightRed: '#fca5a5',
    brightGreen: '#86efac',
    brightYellow: '#fde68a',
    brightBlue: '#93c5fd',
    brightMagenta: '#d8b4fe',
    brightCyan: '#5eead4',
    brightWhite: '#ffffff',
  },
}
