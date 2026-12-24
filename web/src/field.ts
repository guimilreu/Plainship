/** The grid of dots behind the panel. */

type Rgb = [number, number, number]

const STOPS: [number, Rgb][] = [
  [0, [77, 124, 255]],
  [0.32, [164, 92, 255]],
  [0.56, [255, 79, 139]],
  [0.78, [255, 138, 61]],
  [1, [255, 209, 102]],
]

/** Cool to hot, for a value from 0 to 1. */
export function ramp(value: number): string {
  const v = Math.min(1, Math.max(0, value))
  const index = Math.max(1, STOPS.findIndex(([at]) => at >= v))
  const [from, a] = STOPS[index - 1]!
  const [to, b] = STOPS[index]!
  const k = (v - from) / (to - from)
  const [red, green, blue] = a.map((channel, i) => Math.round(channel + (b[i]! - channel) * k))
  return `rgb(${red} ${green} ${blue})`
}

export const prefersCalm = () => matchMedia('(prefers-reduced-motion: reduce)').matches

const KEEP_CLEAR = '[data-clear], .pill, .entry, .segments'

export class Field {
  width = 0
  height = 0
  onResize = () => {}

  private context: CanvasRenderingContext2D
  private observer: ResizeObserver
  private columns = 0
  private rows = 0
  private gapX = 0
  private gapY = 0
  private heat = new Float32Array()
  private clear: DOMRect[] = []
  private frame = 0

  constructor(private canvas: HTMLCanvasElement) {
    this.context = canvas.getContext('2d')!
    this.observer = new ResizeObserver(() => this.resize())
    this.observer.observe(canvas)
  }

  destroy() {
    this.observer.disconnect()
    cancelAnimationFrame(this.frame)
  }

  /** Lights up the dots around a point. */
  warm(x: number, y: number, radius = 62, strength = 0.95) {
    for (let i = 0; i < this.heat.length; i++) {
      const [dotX, dotY] = this.position(i)
      const near = 1 - Math.hypot(dotX - x, dotY - y) / radius
      if (near > 0) this.heat[i] = Math.max(this.heat[i]!, near * strength)
    }
    this.wake()
  }

  /** Draws again, after the text over the dots may have moved. */
  refresh() {
    const box = this.canvas.getBoundingClientRect()
    const elements = this.canvas.parentElement!.querySelectorAll(KEEP_CLEAR)
    this.clear = [...elements].map((element) => {
      const { left, top, width, height } = element.getBoundingClientRect()
      return new DOMRect(left - box.left - 10, top - box.top - 6, width + 20, height + 12)
    })
    this.wake()
  }

  private position(index: number): [number, number] {
    return [
      ((index % this.columns) + 1) * this.gapX,
      (Math.floor(index / this.columns) + 1) * this.gapY,
    ]
  }

  private resize() {
    const { clientWidth: width, clientHeight: height } = this.canvas
    if (!width) return
    const density = Math.min(2, devicePixelRatio || 1)
    this.canvas.width = width * density
    this.canvas.height = height * density
    this.context.setTransform(density, 0, 0, density, 0, 0)
    const gap = width < 600 ? 19 : 25
    this.width = width
    this.height = height
    this.columns = Math.floor((width - gap) / gap)
    this.rows = Math.floor((height - gap) / gap)
    this.gapX = width / (this.columns + 1)
    this.gapY = height / (this.rows + 1)
    this.heat = new Float32Array(this.columns * this.rows)
    this.refresh()
    this.onResize()
  }

  private wake() {
    this.frame ||= requestAnimationFrame(() => {
      this.frame = 0
      if (this.draw()) this.wake()
    })
  }

  /** Returns whether something is still moving. */
  private draw(): boolean {
    const { context, columns, rows } = this
    const fade = prefersCalm() ? 0 : 0.93
    const scale = this.width < 600 ? 0.8 : 1
    let moving = false
    context.clearRect(0, 0, this.width, this.height)
    for (let i = 0; i < this.heat.length; i++) {
      const column = i % columns
      const row = Math.floor(i / columns)
      const corner = (row === 0 || row === rows - 1) && (column === 0 || column === columns - 1)
      const heat = this.heat[i]!
      this.heat[i] = heat > 0.02 ? heat * fade : 0
      moving ||= heat > 0.02
      if (corner) continue
      const [x, y] = this.position(i)
      if (this.clear.some((r) => x > r.left && x < r.right && y > r.top && y < r.bottom)) continue
      const lit = heat > 0.06
      context.fillStyle = lit ? ramp(0.25 + heat * 0.75) : '#ffffff30'
      context.beginPath()
      context.arc(x, y, (lit ? 1.7 + heat * 7 : 1.5) * scale, 0, Math.PI * 2)
      context.fill()
    }
    return moving
  }
}
