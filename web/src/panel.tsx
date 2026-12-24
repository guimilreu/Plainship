import {
  type PointerEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react'
import { Field, type Line, prefersCalm } from './field'
import { Ship } from './ship'

/** What the ship is doing. It always repeats something written in the panel. */
export type Pose = 'flying' | 'waiting' | 'warming' | 'crashed' | 'parked' | 'launching' | 'gone'

export interface Chart extends Line {
  /** The column of the moment on the screen, or null for now. */
  selected: number | null
  select: (column: number) => void
  /** What happened there, in words. */
  describe: (column: number) => string
}

interface Props {
  pose: Pose
  chart?: Chart
  /** Tells how many columns fit in the chart. */
  onColumns?: (columns: number) => void
  header?: ReactNode
  /** Puts the ship in the center, for the screens that lead to a launch. */
  centered?: boolean
  onLaunched?: () => void
  children: ReactNode
}

export function Panel(props: Props) {
  const { pose, chart, onColumns, header, centered = false, onLaunched, children } = props
  const canvas = useRef<HTMLCanvasElement>(null)
  const ship = useRef<HTMLDivElement>(null)
  const message = useRef<HTMLDivElement>(null)
  const field = useRef<Field>(null)
  const [pointed, setPointed] = useState<number | null>(null)
  const [size, setSize] = useState({ width: 0, columns: 0 })
  const selected = chart?.selected ?? null
  // Its place depends on the last value, and not on the whole chart.
  const level = chart?.heights[selected ?? chart.heights.length - 1] ?? 0
  const hasChart = chart !== undefined

  const place = useCallback(() => {
    const dots = field.current
    const element = ship.current
    if (!dots?.width || !element || pose === 'launching' || pose === 'gone') return
    const { width, height } = dots
    const edge = width - (width < 600 ? 40 : 60)
    const [column, top] = dots.top(selected ?? dots.lineColumns - 1)
    const x = centered ? width / 2 : selected === null ? edge : column
    // At the end of the trail now, and over the moment in the past.
    const flying = selected === null ? Math.min(height - 46, top) : top - 26
    const [y, angle] = {
      flying: [hasChart ? flying : height * 0.7, 90],
      waiting: [height - 70, 0],
      warming: [height - 70, 0],
      crashed: [height - 48, 152],
      parked: [height - 52, 0],
    }[pose] as [number, number]
    element.style.translate = `${x}px ${y}px`
    element.style.rotate = `${angle}deg`
    element.style.scale = centered ? '1' : '0.78'
    // The first position is where it is, not a movement.
    requestAnimationFrame(() => element.classList.add('ready'))
  }, [pose, centered, selected, level, hasChart])

  useEffect(() => {
    const dots = new Field(canvas.current!)
    field.current = dots
    return () => dots.destroy()
  }, [])

  useEffect(() => {
    const dots = field.current!
    dots.onResize = () => {
      place()
      setSize({ width: dots.width, columns: dots.lineColumns })
      onColumns?.(dots.lineColumns)
    }
    place()
  }, [place, onColumns])

  // Before `place`, which asks where the line is.
  useLayoutEffect(() => field.current?.setLine(chart ?? null), [chart])
  useEffect(() => field.current?.point(pointed), [pointed])

  // The dots leave room for what is written, whichever component changes it.
  useEffect(() => {
    const refresh = () => field.current?.refresh()
    const observer = new MutationObserver(refresh)
    observer.observe(message.current!.parentElement!, { childList: true, characterData: true, subtree: true })
    refresh()
    document.fonts.ready.then(refresh)
    return () => observer.disconnect()
  }, [])

  useEffect(() => {
    if (pose !== 'warming' || prefersCalm()) return
    let frame = 0
    const burn = () => {
      const dots = field.current!
      const x = centered ? dots.width / 2 : dots.width - (dots.width < 600 ? 56 : 84)
      dots.warm(x, dots.height - 24, centered ? 110 : 60)
      frame = requestAnimationFrame(burn)
    }
    frame = requestAnimationFrame(burn)
    return () => cancelAnimationFrame(frame)
  }, [pose, centered])

  useEffect(() => {
    if (pose !== 'launching') return
    const element = ship.current!
    const dots = field.current!
    if (prefersCalm()) {
      onLaunched?.()
      return
    }
    const x = dots.width / 2
    const from = dots.height - 70
    // Far enough to leave the window, and not only the panel.
    const distance = canvas.current!.getBoundingClientRect().bottom + 120
    const start = performance.now()
    let frame = 0
    const fly = (time: number) => {
      const progress = Math.min(1, Math.max(0, (time - start) / 1100))
      const y = from - progress ** 2 * distance
      element.style.translate = `${x}px ${y}px`
      for (let i = 1; i < 9; i++) dots.warm(x, y + 30 + i * 32, 46, 1 - i * 0.08)
      if (progress < 1) {
        frame = requestAnimationFrame(fly)
      } else {
        onLaunched?.()
      }
    }
    element.classList.remove('ready')
    frame = requestAnimationFrame(fly)
    return () => cancelAnimationFrame(frame)
  }, [pose, onLaunched])

  const tip = useRef<HTMLOutputElement>(null)
  useLayoutEffect(() => {
    const element = tip.current
    if (!element || pointed === null) return
    const [x, y] = field.current!.top(pointed)
    const half = element.offsetWidth / 2
    const left = Math.min(size.width - half - 12, Math.max(half + 12, x))
    // Not over the text and the buttons.
    const top = Math.max(y - 48, field.current!.height * 0.6)
    element.style.translate = `${left - half}px ${top}px`
  })

  const pointAt = (event: PointerEvent<HTMLInputElement>) => {
    const box = event.currentTarget.getBoundingClientRect()
    const position = (event.clientX - box.left) / box.width
    setPointed(Math.min(size.columns - 1, Math.max(0, Math.floor(position * size.columns))))
  }

  const warm = (event: PointerEvent) => {
    const box = canvas.current!.getBoundingClientRect()
    field.current!.warm(event.clientX - box.left, event.clientY - box.top)
  }

  return (
    <section className={centered ? 'panel centered' : 'panel'} onPointerMove={warm}>
      <canvas ref={canvas} aria-hidden="true" />
      {header}
      <div ref={message} className="message">
        {children}
      </div>
      {chart && size.columns > 0 && (
        <>
          <input
            type="range"
            className="timeline"
            aria-label="Moment to show"
            aria-valuetext={chart.describe(selected ?? size.columns - 1)}
            min={0}
            max={size.columns - 1}
            value={selected ?? size.columns - 1}
            onChange={(event) => chart.select(Number(event.target.value))}
            onPointerMove={pointAt}
            onPointerLeave={() => setPointed(null)}
            style={{ width: `${(100 * size.columns) / (size.columns + 4)}%` }}
          />
          {pointed !== null && (
            <output ref={tip} className="tip" aria-hidden="true">
              {chart.describe(pointed)}
            </output>
          )}
        </>
      )}
      <div ref={ship} className={`rocket ${pose}${selected === null ? '' : ' past'}`}>
        <Ship />
      </div>
    </section>
  )
}
