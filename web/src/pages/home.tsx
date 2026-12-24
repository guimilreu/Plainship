import { PlusIcon } from '@phosphor-icons/react'
import { Link } from 'wouter'
import type { AppStatus, Overview } from '../api'
import { useLive, useTitle } from '../hooks'
import { Panel, type Pose } from '../panel'
import {
  AppIcon,
  STEPS,
  StateLabel,
  about,
  headline,
  memory,
  needsAttention,
  poseOf,
} from '../status'
import { useTime } from '../time'
import { UsagePanel, bytes } from '../usage'

export function Home() {
  const { overview } = useLive()
  const { at } = useTime()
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
          {at === null && (
            <li>
              <Link href="/new" className="tile add">
                <PlusIcon weight="bold" />
                New app
              </Link>
            </li>
          )}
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
        <small>{app.domains[0] ?? app.repo ?? about(app)}</small>
      </span>
      <span className="facts">
        <StateLabel state={app.state} />
        {app.usage ? (
          <span title="Memory in use">{bytes(app.usage.memory)}</span>
        ) : (
          <span title="Memory limit">{memory(app.memory_mb)}</span>
        )}
      </span>
    </Link>
  )
}

function Summary({ overview }: { overview: Overview }) {
  const { docker_error, proxy_error, server_problem, usage, apps } = overview
  const { at } = useTime()
  const troubled = apps.filter(needsAttention)
  const deploying = apps.find((app) => app.state === 'deploying')
  const running = apps.filter((app) => app.up).length

  if (docker_error) {
    return (
      <Message usage={usage} pose="parked" title="Docker is not answering">
        <p data-clear>Plainship needs it to show and change your apps. It keeps trying.</p>
        <p data-clear className="small">
          {docker_error}
        </p>
      </Message>
    )
  }
  if (proxy_error) {
    return (
      <Message usage={usage} pose="crashed" title="Domains are not working">
        <p data-clear>{proxy_error}</p>
      </Message>
    )
  }
  if (apps.length === 0 && at !== null) {
    return (
      <Message usage={usage} pose="parked" title="Nothing was running">
        <p data-clear>None of the apps you have now existed yet.</p>
      </Message>
    )
  }
  if (apps.length === 0) {
    return (
      <Panel pose="parked">
        <h1 data-clear>Launch your first app</h1>
        <p data-clear>Choose a repository or a Docker image, and Plainship keeps it running.</p>
        <div className="row">
          <Link href="/new" className="pill hot">
            <PlusIcon weight="bold" />
            New app
          </Link>
        </div>
      </Panel>
    )
  }
  if (server_problem) {
    return (
      <Message usage={usage} pose="flying" title="The server is running out of room">
        <p data-clear>{server_problem}</p>
      </Message>
    )
  }
  if (troubled.length > 0) {
    const [app] = troubled as [AppStatus]
    const others = apps.length > troubled.length ? ' The other apps are fine.' : ''
    const title = troubled.length > 1 ? `${troubled.length} apps need you` : headline(app)
    return (
      <Message usage={usage} pose={poseOf(app)} title={title}>
        <p data-clear>
          {troubled.length > 1
            ? `${troubled.map(({ name }) => name).join(', ')}.${others}`
            : `${app.reason ?? app.backup_problem ?? ''}${others}`}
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
      <Message usage={usage} pose="warming" title={headline(deploying)}>
        <p data-clear>{deploying.step ? `${STEPS[deploying.step]}.` : 'Getting ready.'}</p>
      </Message>
    )
  }
  const stopped = apps.length - running
  if (running === 0) {
    return (
      <Message usage={usage} pose="parked" title="Everything is stopped">
        <p data-clear>Open an app to start it again.</p>
      </Message>
    )
  }
  return (
    <Message usage={usage} pose="flying" title="Everything is running">
      <p data-clear>
        {running === 1 ? '1 app is up' : `${running} apps are up`}
        {stopped > 0 && `, and ${stopped} ${stopped === 1 ? 'is' : 'are'} stopped`}.
      </p>
    </Message>
  )
}

interface MessageProps {
  usage: Overview['usage']
  pose: Pose
  title: string
  children: React.ReactNode
}

function Message({ usage, pose, title, children }: MessageProps) {
  return (
    <UsagePanel app={null} usage={usage} pose={pose}>
      <h1 data-clear>{title}</h1>
      {children}
    </UsagePanel>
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
