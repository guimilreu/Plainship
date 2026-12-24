import { type PointerEvent, type ReactNode, useCallback, useEffect, useRef } from 'react'
import { Field, prefersCalm } from './field'
import { Ship } from './ship'

/** What the ship is doing. It always repeats something written in the panel. */
export type Pose = 'flying' | 'waiting' | 'warming' | 'crashed' | 'parked' | 'launching' | 'gone'

interface Props {
  pose: Pose
  /** Puts the ship in the center, for the screens that lead to a launch. */
  centered?: boolean
  onLaunched?: () => void
  children: ReactNode
}

export function Panel({ pose, centered = false, onLaunched, children }: Props) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const ship = useRef<HTMLDivElement>(null)
  const message = useRef<HTMLDivElement>(null)
  const field = useRef<Field>(null)

  const place = useCallback(() => {
    const dots = field.current
    const element = ship.current
    if (!dots?.width || !element || pose === 'launching' || pose === 'gone') return
    const { width, height } = dots
    const x = centered ? width / 2 : width - (width < 600 ? 56 : 84)
    const [y, angle] = {
      flying: [height * 0.7, 90],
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
  }, [pose, centered])

  useEffect(() => {
    const dots = new Field(canvas.current!)
    field.current = dots
    return () => dots.destroy()
  }, [])

  useEffect(() => {
    field.current!.onResize = place
    place()
  }, [place])

  // The dots leave room for what is written, whichever component changes it.
  useEffect(() => {
    const refresh = () => field.current?.refresh()
    const observer = new MutationObserver(refresh)
    observer.observe(message.current!, { childList: true, characterData: true, subtree: true })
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

  const warm = (event: PointerEvent) => {
    const box = canvas.current!.getBoundingClientRect()
    field.current!.warm(event.clientX - box.left, event.clientY - box.top)
  }

  return (
    <section className={centered ? 'panel centered' : 'panel'} onPointerMove={warm}>
      <canvas ref={canvas} aria-hidden="true" />
      <div ref={message} className="message">{children}</div>
      <div ref={ship} className={`rocket ${pose}`}>
        <Ship />
      </div>
    </section>
  )
}
