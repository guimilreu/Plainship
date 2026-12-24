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

const KEPT_LINES = 2000

/** `version` changes when a new container replaces the one being followed. */
export const useLogs = (name: string, version: number | undefined) =>
  useLines(version === undefined ? null : api.logsUrl(name), version)

/** What happened during a deploy, followed while it is in progress. */
export const useDeployLog = (name: string, id: number | undefined) =>
  useLines(id === undefined ? null : api.deployLogUrl(name, id), id)

function useLines(url: string | null, version: number | undefined) {
  const [lines, setLines] = useState<LogLine[]>([])
  useEffect(() => {
    setLines([])
    if (url === null) return
    // A busy app can write thousands of lines a second. Painting them together
    // keeps the page responsive.
    let pending: LogLine[] = []
    let frame = 0
    const source = new EventSource(url)
    source.onopen = () => {
      pending = []
      setLines([])
    }
    // Without this the browser would ask for the finished log again and again.
    source.addEventListener('end', () => source.close())
    source.onmessage = (event) => {
      pending.push(JSON.parse(event.data))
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
  }, [url, version])
  return lines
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
