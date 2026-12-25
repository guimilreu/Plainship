/** When a task repeats, as people choose it, in the time of this browser. */
export type When =
  | { kind: 'minutes'; every: number }
  | { kind: 'hourly'; minute: number }
  | { kind: 'daily'; time: string }
  | { kind: 'weekly'; weekday: number; time: string }
  | { kind: 'monthly'; day: number; time: string }
  | { kind: 'cron'; text: string }

/** They have to fit in an hour, because cron begins again with each one. */
export const EVERY = [1, 2, 5, 10, 15, 20, 30]
/** A later day does not come every month, or moves to another one in UTC. */
export const LAST_DAY = 27
export const WEEKDAYS = [
  'Sunday',
  'Monday',
  'Tuesday',
  'Wednesday',
  'Thursday',
  'Friday',
  'Saturday',
]

const DAY = 24 * 60
const mod = (value: number, size: number) => ((value % size) + size) % size
const now = () => new Date().getTimezoneOffset()

/** The server counts in UTC. The day there can be the one before or after. */
export function toCron(when: When, offset = now()): string {
  if (when.kind === 'cron') return when.text.trim()
  if (when.kind === 'minutes') return when.every === 1 ? '* * * * *' : `*/${when.every} * * * *`
  if (when.kind === 'hourly') return `${mod(when.minute + offset, 60)} * * * *`
  const [hours, minutes] = when.time.split(':').map(Number) as [number, number]
  const total = hours * 60 + minutes + offset
  const at = `${mod(total, 60)} ${Math.floor(mod(total, DAY) / 60)}`
  const shift = Math.floor(total / DAY)
  if (when.kind === 'daily') return `${at} * * *`
  if (when.kind === 'weekly') return `${at} * * ${mod(when.weekday + shift, 7)}`
  // The day before the first one is the last one, whichever it is.
  return `${at} ${when.day + shift || 'L'} * *`
}

export function fromCron(cron: string, offset = now()): When {
  const other: When = { kind: 'cron', text: cron }
  const every = cron === '* * * * *' ? 1 : Number(/^\*\/(\d+) \* \* \* \*$/.exec(cron)?.[1])
  if (EVERY.includes(every)) return { kind: 'minutes', every }
  const hourly = /^(\d+) \* \* \* \*$/.exec(cron)
  if (hourly) return { kind: 'hourly', minute: mod(Number(hourly[1]) - offset, 60) }

  const fields = /^(\d+) (\d+) (\*|\d+|L) \* (\*|\d)$/.exec(cron)
  if (!fields) return other
  const [, minute, hour, day, weekday] = fields as unknown as string[]
  const total = Number(hour) * 60 + Number(minute) - offset
  const shift = Math.floor(total / DAY)
  const local = mod(total, DAY)
  const time = [Math.floor(local / 60), local % 60].map((n) => String(n).padStart(2, '0')).join(':')
  if (day === '*' && weekday === '*') return { kind: 'daily', time }
  if (day === '*') return { kind: 'weekly', weekday: mod(Number(weekday) + shift, 7), time }
  if (weekday !== '*') return other
  // Only the day after the last one is always the same.
  const chosen = day === 'L' ? (shift === 1 ? 1 : 0) : Number(day) + shift
  return chosen >= 1 && chosen <= LAST_DAY ? { kind: 'monthly', day: chosen, time } : other
}

export function inWords(cron: string): string {
  const when = fromCron(cron)
  switch (when.kind) {
    case 'minutes':
      return when.every === 1 ? 'Every minute' : `Every ${when.every} minutes`
    case 'hourly':
      return `Every hour at ${String(when.minute).padStart(2, '0')} minutes past`
    case 'daily':
      return `Every day at ${when.time}`
    case 'weekly':
      return `Every ${WEEKDAYS[when.weekday]} at ${when.time}`
    case 'monthly':
      return `On day ${when.day} of every month at ${when.time}`
    case 'cron':
      return `${when.text} in UTC`
  }
}

/** `tomorrow at 09:00`, for a moment that is still to come. */
export function soon(seconds: number): string {
  const date = new Date(seconds * 1000)
  const today = new Date()
  const time = date.toLocaleTimeString('en', { hour: '2-digit', minute: '2-digit', hour12: false })
  const tomorrow = new Date()
  tomorrow.setDate(today.getDate() + 1)
  if (date.toDateString() === today.toDateString()) return `today at ${time}`
  if (date.toDateString() === tomorrow.toDateString()) return `tomorrow at ${time}`
  const year = date.getFullYear() === today.getFullYear() ? undefined : 'numeric'
  const day = date.toLocaleDateString('en', {
    weekday: 'long',
    month: 'long',
    day: 'numeric',
    year,
  })
  return `${day} at ${time}`
}
