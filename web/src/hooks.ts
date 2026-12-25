import { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react'
import { ApiError, api, type LogLine, type Overview } from './api'
import { prefersCalm } from './field'

interface Live {
  overview: Overview | null
  /** False while the browser is trying to reach the panel again. */
  connected: boolean
}

export const LiveContext = createContext<Live>({ overview: null, connected: true })
export const useLive = () => useContext(LiveContext)

interface Listener {
  message: (event: MessageEvent<string>) => void
  open?: () => void
  /** The connection was lost, and it is trying again. */
  lost?: () => void
  /** For streams with more than one kind of event. */
  events?: Record<string, (event: MessageEvent<string>) => void>
}

/**
 * Listens to a stream until the function it returns is called. Without HTTPS a
 * browser only opens six connections to a server, for all of its tabs, so the
 * ones that nobody sees let go of theirs.
 */
export function listen(
  url: () => string,
  { message, open: opened, lost, events }: Listener,
): () => void {
  let source: EventSource | undefined
  let retry: ReturnType<typeof setTimeout>
  let ended = false
  const close = () => {
    clearTimeout(retry)
    source?.close()
    source = undefined
  }
  const open = () => {
    close()
    if (ended || document.hidden) return
    const current = new EventSource(url())
    source = current
    current.onopen = () => opened?.()
    current.onmessage = message
    for (const [name, handle] of Object.entries(events ?? {})) {
      current.addEventListener(name, handle)
    }
    // Without this the browser would ask for what is finished again and again.
    current.addEventListener('end', () => {
      ended = true
      close()
    })
    current.onerror = () => {
      lost?.()
      // The browser retries lost connections, but gives up on a refusal, which
      // is what an expired session looks like, or a panel that is starting.
      if (current.readyState !== EventSource.CLOSED) return
      api.session().then(
        (session) => session.status !== 'signed_in' && dispatchEvent(new Event('signed-out')),
        () => {},
      )
      retry = setTimeout(open, 2000)
    }
  }
  const update = () => (document.hidden ? close() : source || open())
  document.addEventListener('visibilitychange', update)
  open()
  return () => {
    document.removeEventListener('visibilitychange', update)
    ended = true
    close()
  }
}

export function useLiveSource(): Live {
  const [live, setLive] = useState<Live>({ overview: null, connected: true })
  useEffect(
    () =>
      listen(() => '/api/live', {
        message: (event) => setLive({ overview: JSON.parse(event.data), connected: true }),
        lost: () => setLive((live) => ({ ...live, connected: false })),
      }),
    [],
  )
  return live
}

const KEPT_LINES = 5000
/** How many lines the server sends at a time. */
const PAGE = 500

/** What an app wrote until a moment, or until now and what comes next. */
export function useLogs(name: string, query: string, until: number | null) {
  const [lines, setLines] = useState<LogLine[] | null>(null)
  const [hasEarlier, setHasEarlier] = useState(false)
  const loading = useRef(false)
  const { error, run } = useAction()
  const search = { query, until: until ?? undefined }

  useEffect(() => {
    let closed = false
    let stop: (() => void) | undefined
    const wanted = query.toLowerCase()
    run(async () => {
      const { lines, newest } = await api.logs(name, { query, until: until ?? undefined })
      if (closed) return
      setLines(lines)
      setHasEarlier(lines.length === PAGE)
      if (until !== null) return
      let last = Math.max(newest, ...lines.map(({ id }) => id))
      stop = listen(() => api.liveLogsUrl(name, last), {
        message: (event) => {
          const added: Required<LogLine>[] = JSON.parse(event.data)
          last = Math.max(last, ...added.map(({ id }) => id))
          const matching = added.filter(({ text }) => text.toLowerCase().includes(wanted))
          if (matching.length === 0) return
          setLines((lines) => [...(lines ?? []), ...matching].slice(-KEPT_LINES))
        },
      })
    })
    return () => {
      closed = true
      stop?.()
    }
  }, [name, query, until, run])

  const showEarlier = async () => {
    if (loading.current) return
    loading.current = true
    await run(async () => {
      const page = await api.logs(name, { ...search, before: lines?.[0]?.id })
      setLines((lines) => [...page.lines, ...(lines ?? [])])
      setHasEarlier(page.lines.length === PAGE)
    })
    loading.current = false
  }
  return { lines, error, showEarlier: hasEarlier ? showEarlier : null }
}

/**
 * What happened during a deploy, followed while it is in progress. Null until
 * the server answers.
 */
export function useDeployLog(name: string, id: number | undefined) {
  const [lines, setLines] = useState<LogLine[] | null>(null)
  useEffect(() => {
    setLines(null)
    if (id === undefined) return
    // A build can write thousands of lines a second. Painting them together
    // keeps the page responsive.
    let pending: LogLine[] = []
    let frame = 0
    const stop = listen(() => api.deployLogUrl(name, id), {
      // It always starts from the first line.
      open: () => {
        pending = []
        setLines([])
      },
      message: (event) => {
        const { at, text, error } = JSON.parse(event.data)
        pending.push({ at: Number(at) * 1000, text, error })
        frame ||= requestAnimationFrame(() => {
          const added = pending
          pending = []
          frame = 0
          setLines((lines) => [...(lines ?? []), ...added].slice(-KEPT_LINES))
        })
      },
    })
    return () => {
      cancelAnimationFrame(frame)
      stop()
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
    const focused = document.activeElement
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
      // A button that is off while it works loses the focus.
      requestAnimationFrame(() => {
        if (document.activeElement !== document.body || focused === document.body) return
        const next = focused?.isConnected ? focused : document.querySelector('main')
        if (next instanceof HTMLElement) next.focus({ preventScroll: true })
      })
    }
  }, [])
  const forget = useCallback(() => setError(null), [])
  return { busy, error, run, forget }
}

export const scrollToTop = () => scrollTo({ top: 0, behavior: prefersCalm() ? 'auto' : 'smooth' })

export function useTitle(title: string) {
  useEffect(() => {
    document.title = `${title} | Plainship`
  }, [title])
}
