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
/** The part of the height that a full chart uses. */
const CHART_HEIGHT = 0.44
/** Where the ship flies when it shows what is happening now. */
const ROOM_FOR_SHIP = 3

export interface Line {
  /** From 0 to 1 for each column, or null where nothing is known. */
  heights: (number | null)[]
  /** How hot the top of the chart is, from 0 to 1. */
  heat: number
  /** Columns where something went wrong. */
  marks: Set<number>
}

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
  private line: Line | null = null
  /** What is drawn now, on its way to `line`. */
  private drawn: number[] = []
  private pointed: number | null = null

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

  /** How many columns the chart has, without the ones that the ship needs. */
  get lineColumns() {
    return Math.max(0, this.columns - ROOM_FOR_SHIP)
  }

  setLine(line: Line | null) {
    this.line = line
    this.wake()
  }

  /** Shows which column someone is pointing at. */
  point(column: number | null) {
    this.pointed = column
    this.wake()
  }

  /** The place right above a column of the chart. */
  top(column: number): [number, number] {
    const height = this.line?.heights[column] ?? 0
    const dots = Math.ceil(Math.min(1, height) * this.lineRows)
    return [(column + 1) * this.gapX, (this.rows - dots) * this.gapY]
  }

  private get lineRows() {
    return Math.floor(this.rows * CHART_HEIGHT)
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
    const line = this.line
    for (let column = 0; line && column < this.lineColumns; column++) {
      const target = line.heights[column] ?? 0
      const difference = target - (this.drawn[column] ?? 0)
      const near = prefersCalm() || Math.abs(difference) < 0.004
      this.drawn[column] = near ? target : (this.drawn[column] ?? 0) + difference * 0.16
      moving ||= !near
    }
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
      const up = rows - 1 - row
      let radius = 1.5
      let color = line && up < this.lineRows ? '#ffffff48' : '#ffffff30'
      const known = line?.heights[column] != null && column < this.lineColumns
      if (line && known) {
        // The first dot is always there, to tell nothing from no data.
        const reached = this.drawn[column]! * this.lineRows - up
        const fill = Math.min(1, up === 0 ? Math.max(0.35, reached) : reached)
        if (fill > 0) {
          radius = 1.7 + 3.7 * fill
          color = ramp((up / this.lineRows) * line.heat)
        }
        if (up === 0 && line.marks.has(column)) {
          radius = 5.4
          color = '#ff4d4f'
        } else if (fill > 0 && column === this.pointed) {
          color = '#fff'
        }
      }
      if (heat > 0.06) {
        radius = Math.max(radius, 1.7 + heat * 7)
        color = ramp(0.25 + heat * 0.75)
      }
      context.fillStyle = color
      context.beginPath()
      context.arc(x, y, radius * scale, 0, Math.PI * 2)
      context.fill()
    }
    return moving
  }
}
