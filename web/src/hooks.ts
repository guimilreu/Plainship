import { createContext, useCallback, useContext, useEffect, useState } from 'react'
import { ApiError, api, type LogLine, type Overview } from './api'

interface Live {
  overview: Overview | null
  /** False while the browser is trying to reach the panel again. */
  connected: boolean
}

export const LiveContext = createContext<Live>({ overview: null, connected: true })
export const useLive = () => useContext(LiveContext)

export function useLiveSource(): Live {
  const [live, setLive] = useState<Live>({ overview: null, connected: true })
  useEffect(() => {
    let source: EventSource
    let retry: ReturnType<typeof setTimeout>
    const open = () => {
      source = new EventSource('/api/live')
      source.onmessage = (event) =>
        setLive({ overview: JSON.parse(event.data), connected: true })
      source.onerror = () => {
        setLive((live) => ({ ...live, connected: false }))
        // The browser retries lost connections, but gives up on a refusal,
        // which is what an expired session looks like.
        if (source.readyState === EventSource.CLOSED) {
          api.session().then(
            (session) => session.status !== 'signed_in' && dispatchEvent(new Event('signed-out')),
            () => {},
          )
          retry = setTimeout(open, 2000)
        }
      }
    }
    open()
    return () => {
      clearTimeout(retry)
      source.close()
    }
  }, [])
  return live
}

const KEPT_LINES = 5000
/** How many lines the server sends at a time. */
const PAGE = 500

/** What an app wrote until a moment, or until now and what comes next. */
export function useLogs(name: string, query: string, until: number | null) {
  const [lines, setLines] = useState<LogLine[] | null>(null)
  const [hasEarlier, setHasEarlier] = useState(false)
  const { error, run } = useAction()
  const search = { query, until: until ?? undefined }

  useEffect(() => {
    let closed = false
    let source: EventSource | undefined
    const wanted = query.toLowerCase()
    run(async () => {
      const page = await api.logs(name, { query, until: until ?? undefined })
      if (closed) return
      setLines(page)
      setHasEarlier(page.length === PAGE)
      if (until !== null) return
      const newest = Math.max(0, ...page.map(({ id }) => id))
      source = new EventSource(api.liveLogsUrl(name, newest))
      source.onmessage = (event) => {
        const added: LogLine[] = JSON.parse(event.data)
        const matching = added.filter(({ text }) => text.toLowerCase().includes(wanted))
        if (matching.length === 0) return
        setLines((lines) => [...(lines ?? []), ...matching].slice(-KEPT_LINES))
      }
    })
    return () => {
      closed = true
      source?.close()
    }
  }, [name, query, until, run])

  const showEarlier = () =>
    run(async () => {
      const page = await api.logs(name, { ...search, before: lines?.[0]?.id })
      setLines((lines) => [...page, ...(lines ?? [])])
      setHasEarlier(page.length === PAGE)
    })
  return { lines, error, showEarlier: hasEarlier ? showEarlier : null }
}

/** What happened during a deploy, followed while it is in progress. */
export function useDeployLog(name: string, id: number | undefined) {
  const [lines, setLines] = useState<LogLine[]>([])
  useEffect(() => {
    setLines([])
    if (id === undefined) return
    // A build can write thousands of lines a second. Painting them together
    // keeps the page responsive.
    let pending: LogLine[] = []
    let frame = 0
    const source = new EventSource(api.deployLogUrl(name, id))
    source.onopen = () => {
      pending = []
      setLines([])
    }
    // Without this the browser would ask for the finished log again and again.
    source.addEventListener('end', () => source.close())
    source.onmessage = (event) => {
      const { at, text, error } = JSON.parse(event.data)
      pending.push({ at: Number(at) * 1000, text, error })
      frame ||= requestAnimationFrame(() => {
        const added = pending
        pending = []
        frame = 0
        setLines((lines) => [...lines, ...added].slice(-KEPT_LINES))
      })
    }
    return () => {
      cancelAnimationFrame(frame)
      source.close()
    }
  }, [name, id])
  return lines
}

/** Follows a value that changes while someone types, once they pause. */
export function useSettled<T>(value: T, delay: number) {
  const [settled, setSettled] = useState(value)
  useEffect(() => {
    const timer = setTimeout(() => setSettled(value), delay)
    return () => clearTimeout(timer)
  }, [value, delay])
  return settled
}

/** Runs a request and keeps what the screen needs to show about it. */
export function useAction() {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const run = useCallback(async (action: () => Promise<unknown>) => {
    setBusy(true)
    setError(null)
    try {
      await action()
      return true
    } catch (err) {
      setError(err instanceof ApiError ? err.message : 'Something went wrong. Try again.')
      return false
    } finally {
      setBusy(false)
    }
  }, [])
  return { busy, error, run }
}

export function useTitle(title: string) {
  useEffect(() => {
    document.title = `${title} | Plainship`
  }, [title])
}
