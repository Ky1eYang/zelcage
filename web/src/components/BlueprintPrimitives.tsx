import type { CSSProperties, InputHTMLAttributes, KeyboardEvent, ReactNode, RefObject } from 'react'
import { useEffect, useRef, useState } from 'react'
import { useTheme, type ThemePreference } from '../lib/theme.ts'

function useDrawOnView<T extends HTMLElement>(): {
  ref: RefObject<T | null>
  drawn: boolean
} {
  const ref = useRef<T | null>(null)
  const [drawn, setDrawn] = useState(() => typeof IntersectionObserver === 'undefined')

  useEffect(() => {
    const el = ref.current
    if (!el || drawn) return
    if (typeof IntersectionObserver === 'undefined') return

    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setDrawn(true)
          observer.disconnect()
        }
      },
      { threshold: 0.12, rootMargin: '0px 0px -36px 0px' },
    )
    observer.observe(el)
    return () => observer.disconnect()
  }, [drawn])

  return { ref, drawn }
}

interface FrameRevealProps {
  children: ReactNode
  label?: string
  id?: string
  delayMs?: number
  className?: string
  innerClassName?: string
}

export function FrameReveal({
  children,
  label,
  id,
  delayMs = 0,
  className = '',
  innerClassName = '',
}: FrameRevealProps) {
  const { ref, drawn } = useDrawOnView<HTMLElement>()
  const style = delayMs > 0 ? ({ '--reveal-delay': `${delayMs}ms` } as CSSProperties) : undefined

  return (
    <section
      ref={ref}
      {...(id ? { id } : {})}
      data-drawn={drawn ? 'true' : 'false'}
      {...(style ? { style } : {})}
      className={`mc-frame mc-container ${className}`.trim()}
    >
      <span className="mc-edge mc-edge-top" aria-hidden="true" />
      <span className="mc-edge mc-edge-right" aria-hidden="true" />
      <span className="mc-edge mc-edge-bottom" aria-hidden="true" />
      <span className="mc-edge mc-edge-left" aria-hidden="true" />
      <span className="mc-corner mc-corner-tl" aria-hidden="true" />
      <span className="mc-corner mc-corner-tr" aria-hidden="true" />
      <span className="mc-corner mc-corner-br" aria-hidden="true" />
      <span className="mc-corner mc-corner-bl" aria-hidden="true" />
      {label ? <span className="mc-frame-label">{label}</span> : null}
      <div className={`mc-frame-inner ${innerClassName}`.trim()}>{children}</div>
    </section>
  )
}

interface HatchDividerProps {
  className?: string
}

export function HatchDivider({ className = '' }: HatchDividerProps) {
  const { ref, drawn } = useDrawOnView<HTMLDivElement>()
  return (
    <div
      ref={ref}
      role="separator"
      aria-orientation="horizontal"
      data-drawn={drawn ? 'true' : 'false'}
      className={`mc-hatch-band ${className}`.trim()}
    >
      <span className="mc-hatch-line mc-hatch-top" aria-hidden="true" />
      <span className="mc-hatch-line mc-hatch-bottom" aria-hidden="true" />
    </div>
  )
}

interface StableLabelProps {
  active: string
  options: readonly string[]
  className?: string
}

export function StableLabel({ active, options, className = '' }: StableLabelProps) {
  return (
    <span className={`mc-stable-text ${className}`.trim()}>
      {options.map((opt) => (
        <span key={opt} {...(opt !== active ? { 'aria-hidden': 'true' as const } : {})}>
          {opt}
        </span>
      ))}
    </span>
  )
}

const THEME_LABELS: Record<ThemePreference, string> = {
  light: 'Light',
  dark: 'Dark',
  system: 'Auto',
}
const THEME_LABEL_OPTIONS: readonly string[] = ['Light', 'Dark', 'Auto']

interface ThemeToggleProps {
  compact?: boolean
}

export function ThemeToggle({ compact = false }: ThemeToggleProps) {
  const { preference, resolved, cyclePreference } = useTheme()
  const activeLabel = THEME_LABELS[preference]
  const nextHint =
    preference === 'light'
      ? 'Switch to dark appearance'
      : preference === 'dark'
        ? 'Follow system appearance'
        : 'Switch to light appearance'

  return (
    <button
      type="button"
      onClick={cyclePreference}
      className={`mc-btn ${compact ? 'mc-btn-compact' : ''}`.trim()}
      title={`${nextHint} (current: ${activeLabel}, active: ${resolved})`}
      aria-label={`Appearance: ${activeLabel}. ${nextHint}`}
    >
      <span className="mc-bracket-glyph" aria-hidden="true">
        [
      </span>
      <span aria-hidden="true">{resolved === 'light' ? '☀' : '☾'}</span>
      <StableLabel active={activeLabel} options={THEME_LABEL_OPTIONS} />
      <span className="mc-bracket-glyph" aria-hidden="true">
        ]
      </span>
    </button>
  )
}

interface RulerSection {
  id: string
  index: string
  title: string
}

interface SectionRulerProps {
  sections: readonly RulerSection[]
  side?: 'left' | 'right'
}

export function SectionRuler({ sections, side = 'left' }: SectionRulerProps) {
  const [activeId, setActiveId] = useState<string>(sections[0]?.id ?? '')
  const lockedIdRef = useRef<string | null>(null)
  const stickyBottomRef = useRef<boolean>(false)
  const unlockTimerRef = useRef<number | null>(null)

  useEffect(() => {
    let raf = 0

    const computeActive = () => {
      raf = 0
      const scrollTop = window.scrollY || document.documentElement.scrollTop || 0
      const maxScroll = Math.max(0, document.documentElement.scrollHeight - window.innerHeight)
      // Release sticky-bottom lock if user dragged scrollbar thumb upward.
      if (stickyBottomRef.current && scrollTop < maxScroll - 4) {
        stickyBottomRef.current = false
        lockedIdRef.current = null
      }
      if (lockedIdRef.current !== null) return

      // Bottom-of-page clamp so short trailing sections always activate the final tick.
      if (maxScroll > 0 && scrollTop >= maxScroll - 2) {
        const last = sections[sections.length - 1]?.id
        if (last) {
          setActiveId((prev) => (prev === last ? prev : last))
          return
        }
      }

      const header = document.querySelector('header')
      const headerHeight = header ? header.getBoundingClientRect().height : 56
      const activationY = headerHeight + Math.min(120, window.innerHeight * 0.25)

      let current = sections[0]?.id ?? ''
      for (const s of sections) {
        const el = document.getElementById(s.id)
        if (!el) continue
        if (el.getBoundingClientRect().top <= activationY) {
          current = s.id
        }
      }
      setActiveId((prev) => (prev === current ? prev : current))
    }

    const schedule = () => {
      if (!raf) raf = window.requestAnimationFrame(computeActive)
    }

    const releaseSticky = () => {
      if (stickyBottomRef.current) {
        stickyBottomRef.current = false
        lockedIdRef.current = null
        schedule()
      }
    }

    const onScrollEnd = () => {
      if (!stickyBottomRef.current && lockedIdRef.current !== null) {
        lockedIdRef.current = null
        if (unlockTimerRef.current !== null) {
          window.clearTimeout(unlockTimerRef.current)
          unlockTimerRef.current = null
        }
      }
    }

    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (
        stickyBottomRef.current &&
        ['ArrowDown', 'ArrowUp', 'PageDown', 'PageUp', 'Home', 'End', ' '].includes(e.key)
      ) {
        releaseSticky()
      }
    }

    computeActive()
    window.addEventListener('scroll', schedule, { passive: true })
    window.addEventListener('resize', schedule, { passive: true })
    window.addEventListener('scrollend', onScrollEnd, { passive: true })
    window.addEventListener('wheel', releaseSticky, { passive: true })
    window.addEventListener('touchmove', releaseSticky, { passive: true })
    window.addEventListener('keydown', onKeyDown)
    return () => {
      if (raf) window.cancelAnimationFrame(raf)
      if (unlockTimerRef.current !== null) window.clearTimeout(unlockTimerRef.current)
      window.removeEventListener('scroll', schedule)
      window.removeEventListener('resize', schedule)
      window.removeEventListener('scrollend', onScrollEnd)
      window.removeEventListener('wheel', releaseSticky)
      window.removeEventListener('touchmove', releaseSticky)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [sections])

  const handleClick = (e: React.MouseEvent<HTMLAnchorElement>, id: string) => {
    const target = document.getElementById(id)
    if (!target) return
    e.preventDefault()

    const scrollTop = window.scrollY || document.documentElement.scrollTop || 0
    const maxScroll = Math.max(0, document.documentElement.scrollHeight - window.innerHeight)
    const header = document.querySelector('header')
    const scrollOffset = (header ? header.getBoundingClientRect().height : 56) + 20
    const rawTop = scrollTop + target.getBoundingClientRect().top - scrollOffset
    const clampedTop = Math.min(Math.max(0, rawTop), maxScroll)

    setActiveId(id)
    lockedIdRef.current = id
    stickyBottomRef.current = rawTop > maxScroll - 2
    if (unlockTimerRef.current !== null) window.clearTimeout(unlockTimerRef.current)
    if (!stickyBottomRef.current) {
      unlockTimerRef.current = window.setTimeout(() => {
        lockedIdRef.current = null
        unlockTimerRef.current = null
      }, 800)
    }

    const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    window.scrollTo({
      top: clampedTop,
      behavior: reducedMotion ? 'auto' : 'smooth',
    })
    window.history.replaceState(null, '', `#${id}`)
  }

  return (
    <nav className="mc-ruler" data-side={side} aria-label="Page sections">
      {sections.map((s) => {
        const isActive = activeId === s.id
        return (
          <a
            key={s.id}
            href={`#${s.id}`}
            className="mc-ruler-item"
            onClick={(e) => handleClick(e, s.id)}
            {...(isActive ? { 'aria-current': 'true' as const } : {})}
          >
            <span className="mc-ruler-tick" aria-hidden="true" />
            <span className="mc-tabular">{s.index}</span>
            <span className="mc-ruler-title">{s.title}</span>
          </a>
        )
      })}
    </nav>
  )
}

interface CommandItem {
  id: string
  label: string
  meta?: string
  onSelect: () => void
}

interface CommandDialogProps {
  open: boolean
  onClose: () => void
  items: readonly CommandItem[]
}

export function CommandDialog({ open, onClose, items }: CommandDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const [query, setQuery] = useState('')
  const [wasOpen, setWasOpen] = useState(open)
  if (open !== wasOpen) {
    setWasOpen(open)
    if (open) setQuery('')
  }

  useEffect(() => {
    const dialog = dialogRef.current
    if (!dialog) return
    // `closedby` is not yet in the React DOM typings. Safari ignores it; the
    // pointer fallback below covers light-dismiss there.
    dialog.setAttribute('closedby', 'any')
    if (open) {
      if (!dialog.open) dialog.showModal()
      requestAnimationFrame(() => inputRef.current?.focus())
    } else if (dialog.open) {
      dialog.close()
    }
  }, [open])

  useEffect(() => {
    const dialog = dialogRef.current
    if (!dialog) return
    if ('closedBy' in HTMLDialogElement.prototype) return

    const outside = (event: PointerEvent) => {
      const rect = dialog.getBoundingClientRect()
      return (
        event.clientX < rect.left ||
        event.clientX > rect.right ||
        event.clientY < rect.top ||
        event.clientY > rect.bottom
      )
    }
    let pressedOutside = false
    const onPointerDown = (event: PointerEvent) => {
      pressedOutside = outside(event)
    }
    const onPointerUp = (event: PointerEvent) => {
      if (pressedOutside && outside(event)) dialog.close()
      pressedOutside = false
    }
    dialog.addEventListener('pointerdown', onPointerDown)
    dialog.addEventListener('pointerup', onPointerUp)
    return () => {
      dialog.removeEventListener('pointerdown', onPointerDown)
      dialog.removeEventListener('pointerup', onPointerUp)
    }
  }, [])

  const normalized = query.trim().toLowerCase()
  const filtered = normalized
    ? items.filter(
        (item) =>
          item.label.toLowerCase().includes(normalized) ||
          (item.meta?.toLowerCase().includes(normalized) ?? false),
      )
    : items

  const handleInputKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing) return
    if (e.key === 'Enter' && filtered[0]) {
      e.preventDefault()
      filtered[0].onSelect()
      onClose()
    }
  }

  return (
    <dialog ref={dialogRef} className="mc-dialog" onClose={onClose} aria-labelledby="mc-cmd-title">
      <div className="flex items-center justify-between border-b border-[var(--border)] bg-[var(--bg-subtle)] px-4 py-2.5">
        <h1
          id="mc-cmd-title"
          className="mc-mono m-0 text-xs font-medium tracking-wider text-[var(--text-2)] uppercase"
        >
          Command Palette
        </h1>
        <button
          type="button"
          className="mc-btn mc-btn-compact"
          onClick={onClose}
          aria-label="Close command palette"
        >
          <span className="mc-bracket-glyph" aria-hidden="true">
            [
          </span>
          Esc
          <span className="mc-bracket-glyph" aria-hidden="true">
            ]
          </span>
        </button>
      </div>

      <div className="border-b border-[var(--border)] p-3">
        <input
          ref={inputRef}
          type="search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={handleInputKeyDown}
          placeholder="Filter sessions, sections, or theme actions…"
          aria-label="Filter commands"
          className="mc-input w-full"
        />
      </div>

      <div className="mc-scroll-pane max-h-72 overflow-y-auto divide-y divide-[var(--border)]">
        {filtered.length === 0 ? (
          <p className="px-4 py-6 text-center text-xs text-[var(--text-3)]">No matching actions</p>
        ) : (
          filtered.map((item) => (
            <button
              key={item.id}
              type="button"
              onClick={() => {
                item.onSelect()
                onClose()
              }}
              className="flex w-full items-center justify-between gap-3 px-4 py-2.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--bg-subtle)]"
            >
              <span className="truncate">{item.label}</span>
              {item.meta ? (
                <span className="mc-mono shrink-0 text-xs text-[var(--text-3)]">{item.meta}</span>
              ) : null}
            </button>
          ))
        )}
      </div>
    </dialog>
  )
}

interface CheckboxProps extends Omit<InputHTMLAttributes<HTMLInputElement>, 'type'> {
  label: string
}

export function Checkbox({ label, className = '', ...inputProps }: CheckboxProps) {
  return (
    <label className={`mc-checkbox ${className}`.trim()}>
      <input type="checkbox" className="mc-checkbox-input" {...inputProps} />
      <span className="mc-checkbox-box" aria-hidden="true">
        <svg viewBox="0 0 12 12" className="h-3 w-3" fill="none">
          <path
            d="M2.2 6.3 4.8 8.9 9.8 3.2"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="square"
          />
        </svg>
      </span>
      <span className="mc-mono text-xs text-[var(--text-2)]">{label}</span>
    </label>
  )
}
