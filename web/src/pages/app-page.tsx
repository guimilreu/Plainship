import {
  ArrowClockwiseIcon,
  ArrowLeftIcon,
  ArrowCounterClockwiseIcon,
  ArrowSquareOutIcon,
  CheckIcon,
  HourglassIcon,
  MagnifyingGlassIcon,
  PlayIcon,
  ProhibitIcon,
  RocketLaunchIcon,
  StopIcon,
  XIcon,
} from '@phosphor-icons/react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Link } from 'wouter'
import { type AppDetails, type AppStatus, type Deploy, type LogLine, api } from '../api'
import { useAction, useDeployLog, useLive, useLogs, useTitle } from '../hooks'
import { Panel } from '../panel'
import { Domains, Environment, Settings } from './app-settings'
import { STEPS, ago, headline, poseOf, shortImage, time, versionOf } from '../status'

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
        : app.repo && app.deploy
          ? versionOf(app.deploy)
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
          {app.repo && (
            <button
              className="pill ghost"
              disabled={busy}
              onClick={() => run(() => api.deploy(name))}
            >
              <RocketLaunchIcon weight="fill" />
              Deploy
            </button>
          )}
          {restart}
          {stop}
        </>
      )
      break
    case 'deploying':
      text = app.step ? `${STEPS[app.step]}.` : 'Getting ready.'
      actions = (
        <button className="pill ghost" disabled={busy} onClick={() => run(() => api.cancel(name))}>
          Cancel
        </button>
      )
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
  const wanted = query.trim().toLowerCase()
  const shown = wanted ? lines.filter(({ text }) => text.toLowerCase().includes(wanted)) : lines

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
        <Lines lines={shown} query={wanted} label={`Logs of ${app.name}`} />
      )}
    </>
  )
}

function Lines({ lines, query = '', label }: { lines: LogLine[]; query?: string; label: string }) {
  const box = useRef<HTMLOListElement>(null)
  const atEnd = useRef(true)

  // Follows new lines, unless someone scrolled up to read.
  useLayoutEffect(() => {
    if (atEnd.current) box.current?.scrollTo({ top: box.current.scrollHeight })
  }, [lines])

  return (
    <ol
      className="log"
      ref={box}
      tabIndex={0}
      aria-label={label}
      onScroll={({ currentTarget: el }) => {
        atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40
      }}
    >
      {lines.map((line, index) => (
        <li key={`${line.at} ${index}`} className={line.error ? 'stderr' : undefined}>
          <time>{clock(line.at)}</time>
          <span>
            <Highlight text={line.text} query={query} />
          </span>
        </li>
      ))}
    </ol>
  )
}

/** Docker writes times as text, and deploys as seconds. */
const clock = (at: string) =>
  at && new Date(/^\d+$/.test(at) ? Number(at) * 1000 : at).toLocaleTimeString([], { hour12: false })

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
  // The commit is only known after the deploy started.
  const status = `${app.deploy?.id} ${app.deploy?.status} ${app.deploy?.commit_sha}`
  useEffect(refresh, [status, refresh])

  if (!details) return error ? <p className="empty">{error}</p> : <div aria-busy="true" />
  const props = { app, details, refresh }
  if (tab === 'domains') return <Domains {...props} />
  if (tab === 'settings') return <Settings {...props} />
  return <Deploys app={app} details={details} />
}

function Deploys({ app, details: { deploys } }: { app: AppStatus; details: AppDetails }) {
  const { busy, error, run } = useAction()
  const [newest] = deploys
  const current = deploys.find((deploy) => deploy.status === 'succeeded')
  const [open, setOpen] = useState<number>()

  // The log is what matters in the middle of a deploy, or after it went wrong.
  // Once it is open, only a person closes it.
  const interesting = newest?.status === 'active' || newest?.status === 'failed'
  useEffect(() => {
    if (interesting) setOpen(newest?.id)
  }, [interesting, newest?.id])

  return (
    <>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      <ol className="list">
        {deploys.map((deploy) => (
          <li key={deploy.id} className="deploy">
            <span className={`mark ${deploy.status}`} aria-hidden="true">
              {MARKS[deploy.status]}
            </span>
            <div>
              <strong>{versionOf(deploy)}</strong>
              <small>
                {deploy === current ? 'Current' : RESULTS[deploy.status]}, {KINDS[deploy.kind]}{' '}
                {ago(deploy.started_at)}
                {deploy.commit_sha && ` from ${deploy.commit_sha.slice(0, 7)}`}
                {deploy.status === 'failed' && `. ${deploy.error}`}
              </small>
            </div>
            <div className="row end">
              {deploy.status === 'succeeded' &&
                deploy !== current &&
                (deploy.image_id || deploy.commit_sha) && (
                  <button
                    className="pill"
                    disabled={busy || app.state === 'deploying'}
                    onClick={() => run(() => api.rollBack(app.name, deploy.id))}
                  >
                    <ArrowCounterClockwiseIcon weight="bold" />
                    Go back to this
                  </button>
                )}
              <button
                className="pill"
                aria-expanded={open === deploy.id}
                onClick={() => setOpen(open === deploy.id ? undefined : deploy.id)}
              >
                {open === deploy.id ? 'Hide log' : 'Log'}
              </button>
            </div>
            {open === deploy.id && <DeployLog name={app.name} deploy={deploy} />}
          </li>
        ))}
      </ol>
    </>
  )
}

const MARKS: Record<Deploy['status'], React.ReactNode> = {
  active: <HourglassIcon weight="bold" />,
  succeeded: <CheckIcon weight="bold" />,
  failed: <XIcon weight="bold" />,
  canceled: <ProhibitIcon weight="bold" />,
}
const RESULTS = {
  active: 'In progress',
  succeeded: 'Replaced',
  failed: 'Failed',
  canceled: 'Canceled',
}
const KINDS = { deploy: 'deployed', restart: 'restarted', rollback: 'brought back' }

function DeployLog({ name, deploy }: { name: string; deploy: Deploy }) {
  const lines = useDeployLog(name, deploy.id)
  if (lines.length === 0) {
    return (
      <p className="log">
        {deploy.status === 'active' ? 'Waiting for the first line.' : 'This deploy has no log.'}
      </p>
    )
  }
  return <Lines lines={lines} label={`Log of ${versionOf(deploy)}`} />
}
