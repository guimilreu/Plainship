import {
  ArrowClockwiseIcon,
  ArrowLeftIcon,
  CheckIcon,
  HourglassIcon,
  MagnifyingGlassIcon,
  PlayIcon,
  StopIcon,
  XIcon,
} from '@phosphor-icons/react'
import { type FormEvent, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Link, useLocation } from 'wouter'
import { type AppStatus, type Deploy, api } from '../api'
import { useAction, useLive, useLogs, useTitle } from '../hooks'
import { Panel } from '../panel'
import { STEPS, ago, headline, poseOf, shortImage, time } from '../status'

const TABS = ['logs', 'deploys', 'settings'] as const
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
          {current === 'deploys' && <Deploys app={app} />}
          {current === 'settings' && <Settings app={app} />}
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
          {restart}
          {stop}
        </>
      )
      break
    case 'deploying':
      text = app.step ? `${STEPS[app.step]}.` : 'Getting ready.'
      break
    case 'stopped':
      text = 'It uses no memory or CPU until you start it.'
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

function Deploys({ app }: { app: AppStatus }) {
  const [deploys, setDeploys] = useState<Deploy[] | null>(null)
  const { error, run } = useAction()
  const status = `${app.deploy?.id} ${app.deploy?.status}`
  useEffect(() => {
    run(async () => setDeploys((await api.show(app.name)).deploys))
  }, [app.name, status, run])

  if (error) return <p className="empty">{error}</p>
  if (!deploys) return <div className="list" aria-busy="true" />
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

function Settings({ app }: { app: AppStatus }) {
  const [, navigate] = useLocation()
  const update = useAction()
  const removal = useAction()
  const [image, setImage] = useState(app.image)
  const [confirming, setConfirming] = useState(false)
  const deploying = app.state === 'deploying'

  const deploy = (event: FormEvent) => {
    event.preventDefault()
    update.run(() => api.deploy(app.name, image))
  }
  const remove = async () => {
    if (await removal.run(() => api.remove(app.name))) navigate('/')
  }

  return (
    <div className="settings">
      <form className="card" onSubmit={deploy}>
        <h2>Image</h2>
        <label className="field">
          Docker image
          <input
            value={image}
            onChange={(event) => setImage(event.target.value)}
            autoCapitalize="none"
            spellCheck={false}
            required
          />
          <small>The current version keeps running until the new one is ready.</small>
        </label>
        {update.error && (
          <p className="error" role="alert">
            {update.error}
          </p>
        )}
        <button className="pill dark" disabled={update.busy || deploying}>
          Deploy this image
        </button>
      </form>
      <section className="card">
        <h2>Delete {app.name}</h2>
        <p>This stops the app and removes it, together with its logs. It cannot be undone.</p>
        {removal.error && (
          <p className="error" role="alert">
            {removal.error}
          </p>
        )}
        <div className="row">
          {confirming ? (
            <>
              <button className="pill danger" onClick={remove} disabled={removal.busy}>
                Yes, delete {app.name}
              </button>
              <button className="pill" onClick={() => setConfirming(false)} autoFocus>
                Keep it
              </button>
            </>
          ) : (
            <button className="pill" onClick={() => setConfirming(true)} disabled={deploying}>
              Delete app
            </button>
          )}
        </div>
      </section>
    </div>
  )
}
