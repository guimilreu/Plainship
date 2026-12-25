import { ArrowClockwiseIcon } from '@phosphor-icons/react'
import { type ReactNode, createContext, useCallback, useContext, useEffect, useState } from 'react'
import { useLocation } from 'wouter'
import { type Overview, api } from './api'
import { LiveContext, useLive } from './hooks'

const PERIODS = { '1 hour': 3600, '24 hours': 86_400, '7 days': 604_800, '30 days': 2_592_000 }
type Period = keyof typeof PERIODS

interface Time {
  /** The moment that the whole panel shows, or null for now. */
  at: number | null
  /** Where the chart ends while the panel shows the past. */
  end: number | null
  period: Period
  seconds: number
  setPeriod: (period: Period) => void
  /** The chart moves to have the moment, unless it was chosen in the chart. */
  rewind: (at: number | null, isInChart?: boolean) => void
  /** Whether the last moment that someone chose could not be shown. */
  failed: boolean
}

const TimeContext = createContext<Time>(null!)
export const useTime = () => useContext(TimeContext)

const now = () => Math.floor(Date.now() / 1000)

/** Lets the screens inside show any moment without knowing about it. */
export function TimeMachine({ children }: { children: ReactNode }) {
  const live = useLive()
  const [period, choosePeriod] = useState<Period>('24 hours')
  const [failed, setFailed] = useState(false)
  const [{ at, end }, setMoment] = useState<Pick<Time, 'at' | 'end'>>({ at: null, end: null })
  const [past, setPast] = useState<Overview | null>(null)
  const seconds = PERIODS[period]

  const move = useCallback((at: number | null, isInChart: boolean, seconds: number) => {
    setFailed(false)
    setMoment((before) => {
      if (at === null) return { at, end: null }
      const end = before.end ?? now()
      const visible = isInChart || (at > end - seconds && at <= end)
      return { at, end: visible ? end : Math.min(now(), at + Math.floor(seconds / 2)) }
    })
  }, [])
  const rewind = useCallback(
    (at: number | null, isInChart = false) => move(at, isInChart, seconds),
    [move, seconds],
  )
  const setPeriod = (period: Period) => {
    choosePeriod(period)
    move(at, false, PERIODS[period])
  }

  useEffect(() => {
    if (at === null) {
      setPast(null)
      return
    }
    // While someone drags, only the moments where they pause are asked for.
    let old = false
    const timer = setTimeout(() => {
      api.past(at).then(
        (overview) => old || setPast(overview),
        () => {
          if (old) return
          move(null, false, 0)
          setFailed(true)
        },
      )
    }, 60)
    return () => {
      old = true
      clearTimeout(timer)
    }
  }, [at, move])

  // These screens change things, which only makes sense now.
  const [location] = useLocation()
  const isPresentOnly = location === '/new' || location.startsWith('/settings')
  useEffect(() => {
    if (isPresentOnly) rewind(null)
  }, [isPresentOnly, rewind])

  // Until the first answer comes, the present stays on the screen.
  const overview = at === null ? live.overview : (past ?? live.overview)
  return (
    <TimeContext value={{ at, end, period, seconds, setPeriod, rewind, failed }}>
      <LiveContext value={{ ...live, overview }}>{children}</LiveContext>
    </TimeContext>
  )
}

/** Chooses how far back the chart goes, and brings the panel back to now. */
export function TimeBar() {
  const { at, period, setPeriod, rewind, failed } = useTime()
  return (
    <div className="time-bar">
      <fieldset className="segments">
        <legend className="visually-hidden">Period of the chart</legend>
        {Object.keys(PERIODS).map((name) => (
          <label key={name}>
            <input
              type="radio"
              name="period"
              checked={name === period}
              onChange={() => setPeriod(name as Period)}
            />
            {name}
          </label>
        ))}
      </fieldset>
      {failed && <p role="alert">That moment could not be loaded. This is now.</p>}
      {at !== null && (
        <>
          <p role="status">This is how it was {moment(at)}.</p>
          <button className="pill hot" onClick={() => rewind(null)}>
            <ArrowClockwiseIcon weight="bold" />
            Back to now
          </button>
        </>
      )}
    </div>
  )
}

const isSameDay = (a: Date, b: Date) => a.toDateString() === b.toDateString()

/** `today`, `yesterday`, or a date. */
export function day(seconds: number): string {
  const date = new Date(seconds * 1000)
  const yesterday = new Date()
  yesterday.setDate(yesterday.getDate() - 1)
  if (isSameDay(date, new Date())) return 'today'
  if (isSameDay(date, yesterday)) return 'yesterday'
  const year = date.getFullYear() === new Date().getFullYear() ? undefined : 'numeric'
  return date.toLocaleDateString('en', { month: 'long', day: 'numeric', year })
}

export const clock = (seconds: number) =>
  new Date(seconds * 1000).toLocaleTimeString('en', { hour: '2-digit', minute: '2-digit', hour12: false })

export const moment = (seconds: number) => `${day(seconds)} at ${clock(seconds)}`

/** `3 minutes`, for how long something lasted. */
export function duration(seconds: number): string {
  const units = [
    [86_400, 'day'],
    [3600, 'hour'],
    [60, 'minute'],
    [1, 'second'],
  ] as const
  const [size, unit] = units.find(([size]) => seconds >= size) ?? units[3]
  const count = Math.max(1, Math.floor(seconds / size))
  return `${count} ${unit}${count === 1 ? '' : 's'}`
}
