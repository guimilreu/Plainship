import { PlusIcon } from '@phosphor-icons/react'
import { Link } from 'wouter'
import type { AppStatus, Overview } from '../api'
import { useLive, useTitle } from '../hooks'
import { Panel, type Pose } from '../panel'
import { AppIcon, StateLabel, STEPS, headline, memory, poseOf, shortImage } from '../status'

const needsAttention = (app: AppStatus) => app.state === 'crashed' || app.state === 'deploy_failed'

export function Home() {
  const { overview } = useLive()
  useTitle('Apps')
  if (!overview) return <Loading />

  const { apps } = overview
  const sorted = apps.toSorted((a, b) => +needsAttention(b) - +needsAttention(a))
  return (
    <>
      <Summary overview={overview} />
      {apps.length > 0 && (
        <ul className="grid below">
          {sorted.map((app) => (
            <li key={app.name}>
              <Tile app={app} />
            </li>
          ))}
          <li>
            <Link href="/new" className="tile add">
              <PlusIcon weight="bold" />
              New app
            </Link>
          </li>
        </ul>
      )}
    </>
  )
}

function Tile({ app }: { app: AppStatus }) {
  return (
    <Link href={`/apps/${app.name}`} className="tile">
      <AppIcon app={app} />
      <span className="names">
        <strong>{app.name}</strong>
        <small>{app.domains[0] ?? app.repo ?? shortImage(app.image)}</small>
      </span>
      <span className="facts">
        <StateLabel state={app.state} />
        <span title="Memory limit">{memory(app.memory_mb)}</span>
      </span>
    </Link>
  )
}

function Summary({ overview: { docker_error, proxy_error, apps } }: { overview: Overview }) {
  const troubled = apps.filter(needsAttention)
  const deploying = apps.find((app) => app.state === 'deploying')
  const running = apps.filter((app) => app.state === 'running').length

  if (docker_error) {
    return (
      <Message pose="parked" title="Docker is not answering">
        <p data-clear>Plainship needs it to show and change your apps. It keeps trying.</p>
        <p data-clear className="small">
          {docker_error}
        </p>
      </Message>
    )
  }
  if (proxy_error) {
    return (
      <Message pose="crashed" title="Domains are not working">
        <p data-clear>{proxy_error}</p>
      </Message>
    )
  }
  if (apps.length === 0) {
    return (
      <Message pose="parked" title="Launch your first app">
        <p data-clear>Choose a repository or a Docker image, and Plainship keeps it running.</p>
        <div className="row">
          <Link href="/new" className="pill hot">
            <PlusIcon weight="bold" />
            New app
          </Link>
        </div>
      </Message>
    )
  }
  if (troubled.length > 0) {
    const [app] = troubled as [AppStatus]
    const others = apps.length > troubled.length ? ' The other apps are fine.' : ''
    const title = troubled.length > 1 ? `${troubled.length} apps need you` : headline(app)
    return (
      <Message pose={poseOf(app)} title={title}>
        <p data-clear>
          {troubled.length > 1
            ? `${troubled.map(({ name }) => name).join(', ')}.${others}`
            : `${app.reason ?? ''}${others}`}
        </p>
        <div className="row">
          <Link href={`/apps/${app.name}`} className="pill hot">
            Take a look
          </Link>
        </div>
      </Message>
    )
  }
  if (deploying) {
    return (
      <Message pose="warming" title={headline(deploying)}>
        <p data-clear>{deploying.step ? `${STEPS[deploying.step]}.` : 'Getting ready.'}</p>
      </Message>
    )
  }
  const stopped = apps.length - running
  if (running === 0) {
    return (
      <Message pose="parked" title="Everything is stopped">
        <p data-clear>Open an app to start it again.</p>
      </Message>
    )
  }
  return (
    <Message pose="flying" title="Everything is running">
      <p data-clear>
        {running === 1 ? '1 app is up' : `${running} apps are up`}
        {stopped > 0 && `, and ${stopped} ${stopped === 1 ? 'is' : 'are'} stopped`}.
      </p>
    </Message>
  )
}

interface MessageProps {
  pose: Pose
  title: string
  children: React.ReactNode
}

function Message({ pose, title, children }: MessageProps) {
  return (
    <Panel pose={pose}>
      <h1 data-clear>{title}</h1>
      {children}
    </Panel>
  )
}

function Loading() {
  return (
    <div aria-busy="true">
      <Panel pose="parked">
        <h1 data-clear className="visually-hidden">
          Loading your apps
        </h1>
      </Panel>
      <div className="grid below" aria-hidden="true">
        {[0, 1, 2, 3].map((n) => (
          <div key={n} className="tile skeleton" />
        ))}
      </div>
    </div>
  )
}
