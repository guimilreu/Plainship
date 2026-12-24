import {
  ArrowClockwiseIcon,
  ArrowLeftIcon,
  ArrowSquareOutIcon,
  CheckIcon,
  HourglassIcon,
  MagnifyingGlassIcon,
  PlayIcon,
  StopIcon,
  XIcon,
} from '@phosphor-icons/react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Link } from 'wouter'
import { type AppDetails, type AppStatus, api } from '../api'
import { useAction, useLive, useLogs, useTitle } from '../hooks'
import { Panel } from '../panel'
import { Domains, Environment, Settings } from './app-settings'
import { STEPS, ago, headline, poseOf, shortImage, time } from '../status'

const TABS = ['logs', 'deploys', 'domains', 'environment', 'settings'] as const
type Tab = (typeof TABS)[number]

export function AppPage({ name, tab = 'logs' }: { name: string; tab?: string }) {
  const { overview } = useLive()
  useTitle(name)
  if (!overview) return <div aria-busy="true" />

  const app = overview.apps.find((app) => app.name === name)
  if (!app) {
    return (
      <Panel pose="parked">
        <h1 data-clear>There is no {name} here</h1>
        <p data-clear>It may have been deleted.</p>
        <div className="row">
          <Link href="/" className="pill hot">
            All apps
          </Link>
        </div>
      </Panel>
    )
  }

  const current: Tab = TABS.find((t) => t === tab) ?? 'logs'
  return (
    <>
      <Link href="/" className="pill back">
        <ArrowLeftIcon weight="bold" />
        All apps
      </Link>
      <Panel pose={poseOf(app)}>
        <Situation app={app} />
      </Panel>
      <div className="below">
        <nav className="tabs" aria-label={name}>
          {TABS.map((t) => (
            <Link
              key={t}
              href={t === 'logs' ? `/apps/${name}` : `/apps/${name}/${t}`}
              replace
              aria-current={t === current ? 'page' : undefined}
            >
              {t[0]!.toUpperCase() + t.slice(1)}
            </Link>
          ))}
        </nav>
        <div className="sheet">
          {current === 'logs' && <Logs app={app} />}
          {current === 'environment' && <Environment app={app} />}
          {current !== 'logs' && current !== 'environment' && <WithDetails app={app} tab={current} />}
        </div>
      </div>
    </>
  )
}

function Situation({ app }: { app: AppStatus }) {
  const { busy, error, run } = useAction()
  const { name } = app
  const restart = (
    <button className="pill ghost" disabled={busy} onClick={() => run(() => api.restart(name))}>
      <ArrowClockwiseIcon weight="bold" />
      Restart
    </button>
  )
  const stop = (
    <button className="pill ghost" disabled={busy} onClick={() => run(() => api.stop(name))}>
      <StopIcon weight="fill" />
      Stop
    </button>
  )

  let text: string
  let actions: React.ReactNode
  switch (app.state) {
    case 'running':
      text = app.last_crash
        ? `It recovered from a crash at ${time(app.last_crash.at)}. ${app.last_crash.reason}`
        : shortImage(app.image)
      actions = (
        <>
          {app.domains[0] && (
            <a
              className="pill hot"
              href={`https://${app.domains[0]}`}
              target="_blank"
              rel="noreferrer"
            >
              <ArrowSquareOutIcon weight="bold" />
              Visit
            </a>
          )}
          {restart}
          {stop}
        </>
      )
      break
    case 'deploying':
      text = app.step ? `${STEPS[app.step]}.` : 'Getting ready.'
      break
    case 'stopped':
      text = app.reason
        ? `The last deploy failed. ${app.reason}`
        : 'It uses no memory or CPU until you start it.'
      actions = (
        <button className="pill hot" disabled={busy} onClick={() => run(() => api.start(name))}>
          <PlayIcon weight="fill" />
          Start
        </button>
      )
      break
    case 'crashed':
      text = `${app.reason ?? ''} Plainship keeps trying to start it.`
      actions = (
        <>
          {restart}
          {stop}
        </>
      )
      break
    case 'deploy_failed':
      text = app.reason ?? ''
      actions = (
        <button className="pill hot" disabled={busy} onClick={() => run(() => api.deploy(name))}>
          Try again
        </button>
      )
  }
  return (
    <>
      <h1 data-clear>{headline(app)}</h1>
      <p data-clear>{text}</p>
      {actions && <div className="row">{actions}</div>}
      {error && (
        <p data-clear className="problem" role="alert">
          {error}
        </p>
      )}
    </>
  )
}

function Logs({ app }: { app: AppStatus }) {
  const [query, setQuery] = useState('')
  const lines = useLogs(app.name, app.deploy?.id)
  const box = useRef<HTMLOListElement>(null)
  const atEnd = useRef(true)
  const wanted = query.trim().toLowerCase()
  const shown = wanted ? lines.filter(({ text }) => text.toLowerCase().includes(wanted)) : lines

  // Follows new lines, unless someone scrolled up to read.
  useLayoutEffect(() => {
    if (atEnd.current) box.current?.scrollTo({ top: box.current.scrollHeight })
  }, [shown])

  return (
    <>
      <div className="find">
        <label>
          <MagnifyingGlassIcon weight="bold" />
          <span className="visually-hidden">Search in these lines</span>
          <input
            type="search"
            placeholder="Search in these lines"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        </label>
      </div>
      {shown.length === 0 ? (
        <p className="empty">
          {wanted
            ? `Nothing here matches “${query.trim()}”.`
            : `${app.name} has not written anything yet.`}
        </p>
      ) : (
        <ol
          className="log"
          ref={box}
          tabIndex={0}
          aria-label={`Logs of ${app.name}`}
          onScroll={({ currentTarget: el }) => {
            atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40
          }}
        >
          {shown.map((line, index) => (
            <li key={`${line.at} ${index}`} className={line.error ? 'stderr' : undefined}>
              <time dateTime={line.at}>{clock(line.at)}</time>
              <span>
                <Highlight text={line.text} query={wanted} />
              </span>
            </li>
          ))}
        </ol>
      )}
    </>
  )
}

const clock = (at: string) => (at ? new Date(at).toLocaleTimeString([], { hour12: false }) : '')

function Highlight({ text, query }: { text: string; query: string }) {
  const start = query ? text.toLowerCase().indexOf(query) : -1
  if (start < 0) return text
  const end = start + query.length
  return (
    <>
      {text.slice(0, start)}
      <mark>{text.slice(start, end)}</mark>
      {text.slice(end)}
    </>
  )
}

function WithDetails({ app, tab }: { app: AppStatus; tab: 'deploys' | 'domains' | 'settings' }) {
  const [details, setDetails] = useState<AppDetails | null>(null)
  const { error, run } = useAction()
  const { name } = app
  const refresh = useCallback(() => {
    run(async () => setDetails(await api.show(name)))
  }, [name, run])
  const status = `${app.deploy?.id} ${app.deploy?.status}`
  useEffect(refresh, [status, refresh])

  if (!details) return error ? <p className="empty">{error}</p> : <div aria-busy="true" />
  const props = { app, details, refresh }
  if (tab === 'domains') return <Domains {...props} />
  if (tab === 'settings') return <Settings {...props} />
  return <Deploys details={details} />
}

function Deploys({ details: { deploys } }: { details: AppDetails }) {
  const live = deploys.find((deploy) => deploy.status === 'succeeded')
  return (
    <ol className="list">
      {deploys.map((deploy) => (
        <li key={deploy.id}>
          <span className={`mark ${deploy.status}`} aria-hidden="true">
            {
              {
                active: <HourglassIcon weight="bold" />,
                failed: <XIcon weight="bold" />,
                succeeded: <CheckIcon weight="bold" />,
              }[deploy.status]
            }
          </span>
          <div>
            <strong>{shortImage(deploy.image)}</strong>
            <small>
              {ago(deploy.started_at)}
              {deploy.error && `. ${deploy.error}`}
            </small>
          </div>
          <span>
            {deploy === live
              ? 'Current'
              : { active: 'In progress', failed: 'Failed', succeeded: 'Replaced' }[deploy.status]}
          </span>
        </li>
      ))}
    </ol>
  )
}
