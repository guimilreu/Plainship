import { ArrowsDownUpIcon, CpuIcon, HardDrivesIcon, MemoryIcon } from '@phosphor-icons/react'
import { type ReactNode, useEffect, useMemo, useState } from 'react'
import { type Trouble, type Usage, api } from './api'
import { useLive } from './hooks'
import { type Chart, Panel, type Pose } from './panel'
import { TimeBar, clock, day, useTime } from './time'

type Metric = 'cpu' | 'memory' | 'disk' | 'network'

interface Reading {
  value: number
  /** What `value` can reach, when there is such a thing. */
  limit: number | null
  text: string
}

const LABELS: Record<Metric, { label: string; icon: ReactNode }> = {
  cpu: { label: 'CPU', icon: <CpuIcon weight="fill" /> },
  memory: { label: 'Memory', icon: <MemoryIcon weight="fill" /> },
  disk: { label: 'Disk', icon: <HardDrivesIcon weight="fill" /> },
  network: { label: 'Network', icon: <ArrowsDownUpIcon weight="bold" /> },
}
const METRICS = Object.keys(LABELS) as Metric[]

export function bytes(value: number): string {
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let unit = 0
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1024
    unit++
  }
  const digits = unit > 2 && value < 100 ? 1 : 0
  return `${value.toFixed(digits)} ${units[unit]}`
}

function read(usage: Usage, metric: Metric): Reading {
  if (metric === 'cpu') {
    const share = usage.cpu / Math.max(1, usage.cpu_limit)
    return { value: share, limit: 1, text: `${+(share * 100).toFixed(share < 0.095 ? 1 : 0)}%` }
  }
  if (metric === 'memory') {
    return { value: usage.memory, limit: usage.memory_limit, text: bytes(usage.memory) }
  }
  // Only the server has a disk. For an app it is what it reads and writes.
  if (metric === 'disk' && usage.disk_limit > 0) {
    return { value: usage.disk, limit: usage.disk_limit, text: bytes(usage.disk) }
  }
  const value = metric === 'disk' ? usage.read + usage.written : usage.received + usage.sent
  return { value, limit: null, text: `${bytes(value)}/s` }
}

/** What the full height of the chart means. */
function scaleOf(readings: (Reading | null)[], metric: Metric): number {
  const values = readings.map((reading) => reading?.value ?? 0)
  const highest = Math.max(0, ...values)
  const limit = Math.max(0, ...readings.map((reading) => reading?.limit ?? 0))
  if (limit === 0) return Math.max(highest * 1.1, 100 * 1024)
  // Most apps use little CPU, and would look the same as one that is off.
  return metric === 'cpu' ? Math.min(limit, Math.max(highest * 1.1, limit / 5)) : limit
}

interface Props {
  /** Null for the whole server. */
  app: string | null
  usage: Usage | null
  pose: Pose
  children: ReactNode
}

/** The dark panel with what the server or an app uses, now and before. */
export function UsagePanel({ app, usage, pose, children }: Props) {
  const [metric, setMetric] = useState<Metric>('cpu')
  const [columns, setColumns] = useState(0)
  const { at, end, rewind } = useTime()
  const { from, part, points, troubles } = useSeries(app, columns)

  const chart = useMemo((): Chart | undefined => {
    if (columns === 0) return undefined
    const readings = Array.from({ length: columns }, (_, column) => {
      const point = points[column]
      return point ? read(point, metric) : null
    })
    const isNow = at === null
    if (isNow && usage) readings[columns - 1] = read(usage, metric)
    const scale = scaleOf(readings, metric)
    const limit = Math.max(0, ...readings.map((reading) => reading?.limit ?? 0))
    const columnOf = (at: number) =>
      Math.min(columns - 1, Math.max(0, Math.floor((at - from) / part)))
    // The first one of each column, which is where to look for the cause.
    const marks = new Map<number, Trouble>()
    for (const trouble of troubles) {
      if (app !== null && trouble.app !== app) continue
      const column = columnOf(trouble.at)
      if (trouble.at >= from && !marks.has(column)) marks.set(column, trouble)
    }
    const timeOf = (column: number) =>
      marks.get(column)?.at ?? Math.min(from + (column + 1) * part - 1, Math.floor(Date.now() / 1000))
    return {
      heights: readings.map((reading) => reading && reading.value / scale),
      heat: limit > 0 ? scale / limit : 0.6,
      marks: new Set(marks.keys()),
      selected: isNow ? null : columnOf(at),
      select: (column) => {
        const endsNow = end === null || Date.now() / 1000 - end < 2 * part
        rewind(endsNow && column >= columns - 1 ? null : timeOf(column), true)
      },
      describe: (column) => {
        const trouble = marks.get(column)
        const time = column === columns - 1 && isNow ? 'Now' : `${date(timeOf(column))}`
        const what = trouble && `${trouble.app} ${trouble.state === 'crashed' ? 'crashed' : 'was not updated'}`
        return [time, readings[column]?.text ?? 'nothing recorded', what].filter(Boolean).join(', ')
      },
    }
  }, [app, at, columns, end, from, metric, part, points, rewind, troubles, usage])

  return (
    <>
      <Panel
        pose={pose}
        chart={chart}
        onColumns={setColumns}
        header={
          <div className="stats" role="group" aria-label="Usage">
            {METRICS.map((name) => (
              <button key={name} aria-pressed={name === metric} onClick={() => setMetric(name)}>
                <i>{LABELS[name].icon}</i>
                <b data-clear>{usage ? read(usage, name).text : '–'}</b>
                <span data-clear>{LABELS[name].label}</span>
              </button>
            ))}
          </div>
        }
      >
        {children}
      </Panel>
      <TimeBar />
    </>
  )
}

const date = (at: number) => (day(at) === 'today' ? clock(at) : `${day(at)} ${clock(at)}`)

interface Series {
  from: number
  /** Seconds in each column. */
  part: number
  points: (Usage | null)[]
  troubles: Trouble[]
}

const NOTHING: Series = { from: 0, part: 1, points: [], troubles: [] }

function useSeries(app: string | null, columns: number): Series {
  const { connected } = useLive()
  const { end, seconds } = useTime()
  const [series, setSeries] = useState(NOTHING)

  useEffect(() => {
    if (columns === 0 || !connected) return
    let old = false
    // Samples are 10 seconds apart. Columns that always begin at the same
    // times do not change shape as the chart moves.
    const part = Math.ceil(seconds / columns / 10) * 10
    const refresh = () => {
      const to = Math.ceil((end ?? Date.now() / 1000) / part) * part
      const from = to - part * columns
      Promise.all([api.usage(app, from, to, columns), api.troubles(from, to)]).then(
        ([points, troubles]) => old || setSeries({ from, part, points, troubles }),
        // The last chart is better than none, and it tries again.
        () => {},
      )
    }
    refresh()
    const timer = end === null ? setInterval(refresh, 15_000) : undefined
    return () => {
      old = true
      clearInterval(timer)
    }
  }, [app, columns, connected, end, seconds])

  return series
}
