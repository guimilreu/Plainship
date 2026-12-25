import { expect, test } from '@playwright/test'
import { type When, fromCron, toCron } from '../src/schedule'

const SAO_PAULO = 180
const BERLIN = -60
const KOLKATA = -330

test('a schedule is the same moment here and in UTC', () => {
  const cases: [When, number, string][] = [
    [{ kind: 'minutes', every: 1 }, SAO_PAULO, '* * * * *'],
    [{ kind: 'minutes', every: 15 }, KOLKATA, '*/15 * * * *'],
    [{ kind: 'hourly', minute: 10 }, KOLKATA, '40 * * * *'],
    [{ kind: 'daily', time: '09:05' }, SAO_PAULO, '5 12 * * *'],
    [{ kind: 'daily', time: '00:30' }, BERLIN, '30 23 * * *'],
    // The day changes on the way.
    [{ kind: 'weekly', weekday: 6, time: '22:00' }, SAO_PAULO, '0 1 * * 0'],
    [{ kind: 'weekly', weekday: 0, time: '00:30' }, BERLIN, '30 23 * * 6'],
    [{ kind: 'weekly', weekday: 1, time: '12:00' }, 0, '0 12 * * 1'],
    [{ kind: 'monthly', day: 27, time: '22:00' }, SAO_PAULO, '0 1 28 * *'],
    [{ kind: 'monthly', day: 1, time: '00:30' }, BERLIN, '30 23 L * *'],
    [{ kind: 'monthly', day: 2, time: '00:30' }, BERLIN, '30 23 1 * *'],
  ]
  for (const [when, offset, cron] of cases) {
    expect(toCron(when, offset)).toBe(cron)
    expect(fromCron(cron, offset)).toEqual(when)
  }
})

test('what has no simple name stays an expression', () => {
  for (const cron of ['0 9 * * 1-5', '*/7 * * * *', '0 0 1 1 *', '0 0 1 * 1', '0 12 L * *']) {
    expect(fromCron(cron, 0)).toEqual({ kind: 'cron', text: cron })
  }
  // Seen from São Paulo, it is the last day of the month before.
  expect(fromCron('0 1 1 * *', SAO_PAULO).kind).toBe('cron')
})
