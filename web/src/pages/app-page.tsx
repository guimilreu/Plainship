import {
  ArrowClockwiseIcon,
  ArrowLeftIcon,
  ArrowCounterClockwiseIcon,
  ArrowSquareOutIcon,
  CheckIcon,
  ClockCounterClockwiseIcon,
  HourglassIcon,
  MagnifyingGlassIcon,
  PlayIcon,
  ProhibitIcon,
  RocketLaunchIcon,
  StopIcon,
  XIcon,
} from '@phosphor-icons/react'
import { Fragment, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Link } from 'wouter'
import {
  type AppDetails,
  type AppStatus,
  type Deploy,
  type LogLine,
  type StateEvent,
  api,
} from '../api'
import { ErrorText } from '../form'
import { useAction, useDeployLog, useLive, useLogs, useSettled, useTitle } from '../hooks'
import { Panel } from '../panel'
import { Backups, Connect } from './app-data'
import { Domains, Environment, Settings } from './app-settings'
import { STEPS, StateLabel, about, ago, headline, poseOf, versionOf } from '../status'
import { day, duration, moment, useTime } from '../time'
import { UsagePanel } from '../usage'

type Tab =
  | 'connect'
  | 'logs'
  | 'history'
  | 'backups'
  | 'deploys'
  | 'domains'
  | 'environment'
  | 'settings'
/** What is known about the past. The others show how things are now. */
const PAST_TABS: Tab[] = ['logs', 'history', 'deploys']

/** The first one is what people come for. */
function tabsOf(app: AppStatus | undefined): Tab[] {
  if (app && app.kind !== 'app') {
    return ['connect', 'logs', 'history', 'backups', 'deploys', 'settings']
  }
  const backups: Tab[] = app?.folders.length ? ['backups'] : []
  return ['logs', 'history', ...backups, 'deploys', 'domains', 'environment', 'settings']
}

export function AppPage({ name, tab }: { name: string; tab?: string }) {
  const { overview } = useLive()
  const { at } = useTime()
  useTitle(name)
  if (!overview) return <div aria-busy="true" />

  const app = overview.apps.find((app) => app.name === name)
  if (!app && at === null) {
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

  const tabs = at === null ? tabsOf(app) : PAST_TABS
  const current = tabs.find((t) => t === tab) ?? tabs[0]!
  return (
    <>
      <Link href="/" className="pill back">
        <ArrowLeftIcon weight="bold" />
        All apps
      </Link>
      {/* One panel for every moment, so that the keyboard stays on its slider. */}
      <UsagePanel app={name} usage={app?.usage ?? null} pose={app ? poseOf(app) : 'parked'}>
        {!app ? (
          <>
            <h1 data-clear>{name} was not here yet</h1>
            <p data-clear>Choose a later moment to see it.</p>
          </>
        ) : at === null ? (
          <Situation app={app} />
        ) : (
          <PastSituation app={app} />
        )}
      </UsagePanel>
      {app && (
        <div className="below">
          <nav className="tabs" aria-label={name}>
            {tabs.map((t) => (
              <Link
                key={t}
                href={t === tabsOf(app)[0] ? `/apps/${name}` : `/apps/${name}/${t}`}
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
            {current === 'history' && <History app={app} />}
            {current === 'backups' && <Backups app={app} />}
            {(current === 'connect' ||
              current === 'deploys' ||
              current === 'domains' ||
              current === 'settings') && (
              <WithDetails app={app} tab={current} />
            )}
          </div>
        </div>
      )}
    </>
  )
}

function PastSituation({ app }: { app: AppStatus }) {
  return (
    <>
      <h1 data-clear>{headline(app)}</h1>
      <p data-clear>
        {app.reason ?? (app.deploy?.commit_sha ? versionOf(app.deploy) : about(app))}
      </p>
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
    case 'high_usage':
    case 'running':
      if (app.state === 'high_usage') {
        text = app.reason ?? ''
      } else if (app.backup_problem) {
        text = app.backup_problem
      } else if (app.last_crash) {
        text = `It recovered from a crash ${moment(app.last_crash.at)}. ${app.last_crash.reason}`
      } else {
        text = app.repo && app.deploy ? versionOf(app.deploy) : about(app)
      }
      actions = (
        <>
          {app.state === 'high_usage' && (
            <Link href={`/apps/${name}/settings`} className="pill hot">
              Change its limits
            </Link>
          )}
          {app.state === 'running' && app.backup_problem && (
            <Link href={`/apps/${name}/backups`} className="pill hot">
              Open backups
            </Link>
          )}
          {app.domains[0] && (
            <a
              className={app.state === 'high_usage' ? 'pill ghost' : 'pill hot'}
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
      actions = app.deploy?.kind === 'restore' ? (
        <Link href={`/apps/${name}/backups`} className="pill hot">
          Open backups
        </Link>
      ) : (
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
  const { at } = useTime()
  const [query, setQuery] = useState('')
  const wanted = useSettled(query.trim(), 250)
  const { lines, error, showEarlier } = useLogs(app.name, wanted, at)

  return (
    <>
      <div className="find">
        <label>
          <MagnifyingGlassIcon weight="bold" />
          <span className="visually-hidden">Search in the logs</span>
          <input
            type="search"
            placeholder="Search in the logs"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        </label>
      </div>
      <ErrorText text={error} />
      {lines === null ? (
        <div aria-busy={!error} />
      ) : lines.length === 0 ? (
        <p className="empty">
          {wanted
            ? `Nothing in the logs matches “${wanted}”.`
            : at === null
              ? `${app.name} has not written anything yet.`
              : `${app.name} had not written anything until then.`}
        </p>
      ) : (
        <Lines
          lines={lines}
          query={wanted.toLowerCase()}
          label={`Logs of ${app.name}`}
          showEarlier={showEarlier}
        />
      )}
    </>
  )
}

interface LinesProps {
  lines: LogLine[]
  query?: string
  label: string
  showEarlier?: (() => void) | null
}

function Lines({ lines, query = '', label, showEarlier }: LinesProps) {
  const box = useRef<HTMLOListElement>(null)
  const atEnd = useRef(true)
  const before = useRef({ first: lines[0], height: 0 })

  // Follows new lines, unless someone scrolled up to read. Earlier lines come
  // in above the ones they are reading, which stay in their place.
  useLayoutEffect(() => {
    const element = box.current!
    const { first, height } = before.current
    if (atEnd.current) {
      element.scrollTop = element.scrollHeight
    } else if (first !== lines[0] && lines.includes(first!)) {
      element.scrollTop += element.scrollHeight - height
    }
    before.current = { first: lines[0], height: element.scrollHeight }
  }, [lines])

  let previous = 'today'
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
      {showEarlier && (
        <li className="more">
          <button className="pill" onClick={showEarlier}>
            Show earlier lines
          </button>
        </li>
      )}
      {lines.map((line, index) => {
        const today = day(line.at / 1000)
        const isNewDay = today !== previous
        previous = today
        return (
          <Fragment key={line.id ?? index}>
            {isNewDay && <li className="day">{today}</li>}
            <li className={line.error ? 'stderr' : undefined}>
              <time>{exactTime(line.at)}</time>
              <span>
                <Highlight text={line.text} query={query} />
              </span>
            </li>
          </Fragment>
        )
      })}
    </ol>
  )
}

const exactTime = (at: number) => new Date(at).toLocaleTimeString('en', { hour12: false })

/** Every change of state, and the way back to each one. */
function History({ app }: { app: AppStatus }) {
  const { at, rewind } = useTime()
  const [events, setEvents] = useState<StateEvent[] | null>(null)
  const { error, run } = useAction()
  useEffect(() => {
    run(async () => setEvents(await api.history(app.name, at)))
  }, [app.name, app.state, at, run])

  if (!events) return error ? <p className="empty">{error}</p> : <div aria-busy="true" />
  if (events.length === 0) return <p className="empty">Nothing was recorded until then.</p>
  return (
    <ol className="list">
      {events.map((event, index) => (
        <li key={event.at}>
          <div>
            <strong>
              <StateLabel state={event.state} />
            </strong>
            <small>
              {moment(event.at)}
              {(index > 0 || at === null) &&
                `, for ${duration((events[index - 1]?.at ?? Date.now() / 1000) - event.at)}`}
              {event.reason && `. ${event.reason}`}
            </small>
          </div>
          <button
            className="pill"
            onClick={() => {
              rewind(event.at)
              scrollTo({ top: 0, behavior: 'smooth' })
            }}
          >
            <ClockCounterClockwiseIcon weight="bold" />
            See this moment
          </button>
        </li>
      ))}
    </ol>
  )
}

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

function WithDetails({ app, tab }: { app: AppStatus; tab: Tab }) {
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
  if (tab === 'connect') return <Connect {...props} />
  if (tab === 'domains') return <Domains {...props} />
  if (tab === 'settings') return <Settings {...props} />
  return <Deploys app={app} details={details} />
}

function Deploys({ app, details }: { app: AppStatus; details: AppDetails }) {
  const { at } = useTime()
  const deploys = details.deploys.filter(({ started_at }) => at === null || started_at <= at)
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
              {at === null &&
                app.kind === 'app' &&
                deploy.status === 'succeeded' &&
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
const KINDS = {
  deploy: 'deployed',
  restart: 'restarted',
  rollback: 'brought back',
  restore: 'restored from a backup',
  undo: 'switched to the replaced data',
}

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
