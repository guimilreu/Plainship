import {
  ArrowClockwiseIcon,
  ArrowLeftIcon,
  ArrowCounterClockwiseIcon,
  ArrowSquareOutIcon,
  ClockCounterClockwiseIcon,
  MagnifyingGlassIcon,
  PlayIcon,
  RocketLaunchIcon,
  StopIcon,
} from '@phosphor-icons/react'
import {
  Fragment,
  Suspense,
  lazy,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react'
import { Link } from 'wouter'
import {
  type AppDetails,
  type AppStatus,
  type Deploy,
  type LogLine,
  type StateEvent,
  api,
} from '../api'
import { FindOut } from '../assistant'
import { ErrorText } from '../form'
import {
  scrollToTop,
  useAction,
  useDeployLog,
  useLive,
  useLogs,
  useSettled,
  useTitle,
} from '../hooks'
import { Panel } from '../panel'
import { Activity } from './activity'
import { Backups, Connect } from './app-data'
import { Domains, Environment, Settings } from './app-settings'
import { Files } from './files'
import { Tasks } from './tasks'
import { FirstSteps } from './catalog'
import { MARKS, STEPS, StateLabel, ago, headline, poseOf, running, versionOf } from '../status'
import { day, duration, moment, useTime } from '../time'
import { UsagePanel } from '../usage'

/** Almost as large as everything else together, so it comes when it is needed. */
const Terminal = lazy(() => import('./terminal'))

type Tab =
  | 'connect'
  | 'logs'
  | 'history'
  | 'backups'
  | 'deploys'
  | 'domains'
  | 'environment'
  | 'activity'
  | 'files'
  | 'tasks'
  | 'terminal'
  | 'settings'
/** What is known about the past. The others show how things are now. */
const PAST_TABS: Tab[] = ['logs', 'history', 'deploys']

/** The first one is what people come for. */
function tabsOf(app: AppStatus | undefined): Tab[] {
  if (app && app.kind !== 'app') {
    return ['connect', 'logs', 'history', 'backups', 'deploys', 'tasks', 'terminal', 'activity', 'settings']
  }
  const data: Tab[] = app?.folders.length ? ['backups', 'files'] : []
  return [
    'logs',
    'history',
    ...data,
    'deploys',
    'domains',
    'environment',
    'tasks',
    'terminal',
    'activity',
    'settings',
  ]
}

export function AppPage({ name, tab }: { name: string; tab?: string }) {
  const { overview } = useLive()
  const { at } = useTime()
  useTitle(name)
  if (!overview) return <div aria-busy="true" />

  const app = overview.apps.find((app) => app.name === name)
  if (!app && at === null && overview.docker_error) {
    return (
      <Panel pose="parked">
        <h1 data-clear>Docker is not answering</h1>
        <p data-clear>{name} can be seen again as soon as it does.</p>
      </Panel>
    )
  }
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
          {app.catalog && at === null && app.up && <FirstSteps app={app} id={app.catalog} />}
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
            {current === 'activity' && <Activity app={name} />}
            {current === 'backups' && <Backups app={app} />}
            {current === 'files' && <Files app={app} />}
            {current === 'tasks' && <Tasks app={app} />}
            {current === 'terminal' && (
              <Suspense fallback={<div aria-busy="true" />}>
                <Terminal app={app} />
              </Suspense>
            )}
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
        {app.reason ?? running(app)}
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

  const deploy = app.repo && (
    <button className="pill ghost" disabled={busy} onClick={() => run(() => api.deploy(name))}>
      <RocketLaunchIcon weight="fill" />
      Deploy
    </button>
  )
  const visit = (style: 'hot' | 'ghost') =>
    app.domains[0] && (
      <a
        className={`pill ${style}`}
        href={`https://${app.domains[0]}`}
        target="_blank"
        rel="noreferrer"
      >
        <ArrowSquareOutIcon weight="bold" />
        Visit
      </a>
    )

  const findOut = (style: 'hot' | 'ghost') => (
    <FindOut question={whatHappened(app)} className={style} />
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
      } else if (app.task_problem) {
        text = app.task_problem
      } else if (app.last_crash) {
        text = `It recovered from a crash ${moment(app.last_crash.at)}. ${app.last_crash.reason}`
      } else {
        text = running(app)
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
          {app.state === 'running' && !app.backup_problem && app.task_problem && (
            <Link href={`/apps/${name}/tasks`} className="pill hot">
              Open tasks
            </Link>
          )}
          {visit(
            app.state === 'high_usage' || app.backup_problem || app.task_problem ? 'ghost' : 'hot',
          )}
          {deploy}
          {restart}
          {stop}
        </>
      )
      break
    case 'deploying':
      text = app.step ? `${STEPS[app.step]}.` : 'Getting ready.'
      actions = <Cancel disabled={busy} onClick={() => run(() => api.cancel(name))} />
      break
    case 'stopped':
      text = app.reason
        ? `The last deploy failed. ${app.reason}`
        : 'It uses no memory or CPU until you start it.'
      actions = (
        <>
          <button className="pill hot" disabled={busy} onClick={() => run(() => api.start(name))}>
            <PlayIcon weight="fill" />
            Start
          </button>
          {app.reason && findOut('ghost')}
        </>
      )
      break
    case 'crashed':
      text = app.reason ?? ''
      actions = (
        <>
          {findOut('hot')}
          {deploy}
          {restart}
          {stop}
        </>
      )
      break
    case 'deploy_failed':
      text = app.reason ?? ''
      actions = (
        <>
          {app.deploy?.kind === 'restore' || app.deploy?.kind === 'undo' ? (
            <Link href={`/apps/${name}/backups`} className="pill hot">
              Open backups
            </Link>
          ) : (
            <button className="pill hot" disabled={busy} onClick={() => run(() => api.retry(name))}>
              Try again
            </button>
          )}
          {findOut('ghost')}
          {app.up && (
            <>
              {visit('ghost')}
              {app.deploy?.kind !== 'deploy' && deploy}
              {restart}
              {stop}
            </>
          )}
        </>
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

/** For the assistant, with the moment, because more can happen since then. */
function whatHappened({ name, state, deploy, last_crash }: AppStatus): string {
  const how = 'Find out what happened, and tell me how to fix it.'
  if (state === 'crashed') {
    const since = last_crash ? ` It crashed ${moment(last_crash.at)}.` : ''
    return `${name} is down.${since} ${how}`
  }
  if (!deploy) return `The last deploy of ${name} failed. ${how}`
  return `Deploy ${deploy.id} of ${name} failed ${moment(deploy.started_at)}. ${how}`
}

/** It takes the place of the button that was just clicked, maybe twice. */
function Cancel({ disabled, onClick }: { disabled: boolean; onClick: () => void }) {
  const [shown] = useState(Date.now)
  return (
    <button
      className="pill ghost"
      disabled={disabled}
      onClick={() => Date.now() - shown > 700 && onClick()}
    >
      Cancel
    </button>
  )
}

function Logs({ app }: { app: AppStatus }) {
  // While someone drags, only the moments where they pause are asked for.
  const at = useSettled(useTime().at, 60)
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
            <Row at={line.at} text={line.text} query={query} />
          </Fragment>
        )
      })}
    </ol>
  )
}

/** Remembered, because an app can add hundreds of lines a second to thousands. */
const Row = memo(({ at, text, query }: { at: number; text: string; query: string }) => (
  <li>
    <time>{exactTime(at)}</time>
    <span>
      <Highlight text={text} query={query} />
    </span>
  </li>
))

const exactTime = (at: number) => new Date(at).toLocaleTimeString('en', { hour12: false })

/** Every change of state, and the way back to each one. */
function History({ app }: { app: AppStatus }) {
  const { at, rewind } = useTime()
  const [events, setEvents] = useState<StateEvent[] | null>(null)
  const { error, run } = useAction()
  useEffect(() => {
    let old = false
    run(async () => {
      const events = await api.history(app.name, at)
      if (!old) setEvents(events)
    })
    return () => {
      old = true
    }
  }, [app.name, app.state, at, run])

  if (!events) return error ? <p className="empty">{error}</p> : <div aria-busy="true" />
  if (events.length === 0) return <p className="empty">Nothing was recorded until then.</p>
  return (
    <ol className="list">
      {events.map((event, index) => (
        <li key={event.at} className="event">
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
              scrollToTop()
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
      <ErrorText text={error} />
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
              {at === null && deploy.status === 'failed' && deploy !== newest && (
                <FindOut
                  question={whatHappened({ ...app, state: 'deploy_failed', deploy })}
                  className=""
                />
              )}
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
  if (!lines?.length) {
    const isComing = lines === null || deploy.status === 'active'
    return (
      <p className="log">{isComing ? 'Waiting for the first line.' : 'This deploy has no log.'}</p>
    )
  }
  return <Lines lines={lines} label={`Log of ${versionOf(deploy)}`} />
}
