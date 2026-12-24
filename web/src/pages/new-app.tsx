import { RocketLaunchIcon } from '@phosphor-icons/react'
import { type FormEvent, useCallback, useEffect, useState } from 'react'
import { Link } from 'wouter'
import { type Repository, api } from '../api'
import { verbatim } from '../form'
import { useAction, useDeployLog, useLive, useTitle } from '../hooks'
import { Panel, type Pose } from '../panel'
import { STEPS, memory } from '../status'

const MEMORY = [256, 512, 1024, 2048]

/** `ghcr.io/acme/My_Shop:2` and `github.com/acme/My_Shop` suggest `my-shop`. */
const suggestName = (from: string) =>
  (from.replace(/\/+$/, '').split('/').pop() ?? '')
    .replace(/[:@].*$|\.git$/, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^[^a-z]+|-+$/g, '')
    .slice(0, 32)

type Stage = 'what' | 'name' | 'launching' | 'launched'
type Kind = 'repository' | 'image'

export function NewApp() {
  const { overview } = useLive()
  const { busy, error, run } = useAction()
  const [stage, setStage] = useState<Stage>('what')
  const [kind, setKind] = useState<Kind>('repository')
  const [from, setFrom] = useState('')
  const [branch, setBranch] = useState('')
  const [directory, setDirectory] = useState('')
  const repositories = useRepositories()
  const [name, setName] = useState('')
  const [memoryMb, setMemoryMb] = useState(512)
  useTitle('New app')

  const app = overview?.apps.find((app) => app.name === name)
  const taken = stage === 'name' && app !== undefined
  const failed = stage === 'launching' && app?.state !== 'running' && app?.state !== 'deploying'

  const choose = (from: string) => {
    setFrom(from)
    setName(suggestName(from))
    setStage('name')
  }
  const launch = async (event: FormEvent) => {
    event.preventDefault()
    const known = repositories?.find(({ name }) => name === from)
    const source =
      kind === 'image'
        ? { image: from }
        : { repo: from, branch, root_dir: directory, installation_id: known?.installation_id }
    if (await run(() => api.create(name, memoryMb, source))) setStage('launching')
  }
  const launched = useCallback(() => setStage('launched'), [])

  let pose: Pose = 'waiting'
  if (stage === 'launching' && app) {
    pose = app.state === 'running' ? 'launching' : failed ? 'crashed' : 'warming'
  }

  return (
    <Panel pose={stage === 'launched' ? 'gone' : pose} centered onLaunched={launched}>
      {stage === 'what' && (
        <form
          onSubmit={(event) => {
            event.preventDefault()
            choose(from.trim())
          }}
        >
          <h1 data-clear>
            <label htmlFor="from">What are we launching?</label>
          </h1>
          <fieldset className="segments">
            <legend className="visually-hidden">Where it comes from</legend>
            {(['repository', 'image'] as const).map((k) => (
              <label key={k}>
                <input
                  type="radio"
                  name="kind"
                  checked={kind === k}
                  onChange={() => {
                    setKind(k)
                    setFrom('')
                  }}
                />
                {{ repository: 'GitHub', image: 'Docker image' }[k]}
              </label>
            ))}
          </fieldset>
          <input
            id="from"
            key={kind}
            className="entry"
            value={from}
            onChange={(event) => setFrom(event.target.value)}
            aria-describedby="from-hint"
            placeholder={{ repository: 'owner/name', image: 'nginx or ghcr.io/user/app:1.2' }[kind]}
            required
            autoFocus
            {...verbatim}
          />
          {kind === 'repository' && repositories ? (
            <Choices repositories={repositories} query={from} onChoose={choose} />
          ) : (
            <p data-clear id="from-hint">
              {kind === 'image' ? (
                'Enter the name of a public Docker image.'
              ) : (
                <>
                  Enter a public repository, or{' '}
                  <Link href="/settings" className="link">
                    connect GitHub
                  </Link>{' '}
                  to use private ones and deploy on every push.
                </>
              )}
            </p>
          )}
          <div className="row">
            <Link href="/" className="pill ghost">
              Cancel
            </Link>
            <button className="pill hot">Continue</button>
          </div>
        </form>
      )}
      {stage === 'name' && (
        <form onSubmit={launch}>
          <h1 data-clear>
            <label htmlFor="name">Give it a name</label>
          </h1>
          <input
            id="name"
            className="entry"
            value={name}
            onChange={(event) => setName(event.target.value)}
            aria-describedby="name-hint"
            aria-invalid={taken || error !== null}
            maxLength={32}
            required
            autoFocus
            {...verbatim}
          />
          <p data-clear id="name-hint" role={error || taken ? 'alert' : undefined}>
            {taken
              ? `You already have an app called ${name}.`
              : (error ?? 'Lowercase letters, numbers, and hyphens.')}
          </p>
          <fieldset className="segments">
            <legend className="visually-hidden">Memory limit</legend>
            {MEMORY.map((mb) => (
              <label key={mb}>
                <input
                  type="radio"
                  name="memory"
                  checked={memoryMb === mb}
                  onChange={() => setMemoryMb(mb)}
                />
                {memory(mb)}
              </label>
            ))}
          </fieldset>
          {kind === 'repository' && (
            <div className="row">
              <input
                className="entry small"
                value={branch}
                onChange={(event) => setBranch(event.target.value)}
                aria-label="Branch"
                placeholder="Branch: default"
                {...verbatim}
              />
              <input
                className="entry small"
                value={directory}
                onChange={(event) => setDirectory(event.target.value)}
                aria-label="Directory"
                placeholder="Directory: all"
                {...verbatim}
              />
            </div>
          )}
          <div className="row">
            <button type="button" className="pill ghost" onClick={() => setStage('what')}>
              Back
            </button>
            <button className="pill hot" disabled={busy || taken}>
              <RocketLaunchIcon weight="fill" />
              Launch
            </button>
          </div>
        </form>
      )}
      {stage === 'launching' && !(app && failed) && (
        <div>
          <h1 data-clear>Launching {name}</h1>
          <p data-clear role="status">
            {app?.step ? STEPS[app.step] : 'Getting ready'}
          </p>
          {app?.repo && app.state === 'deploying' && <Ticker name={name} id={app.deploy?.id} />}
        </div>
      )}
      {stage === 'launching' && app && failed && (
        <div role="alert">
          <h1 data-clear>{name} did not launch</h1>
          <p data-clear>{app.reason}</p>
          <div className="row">
            {app.repo && (
              <Link href={`/apps/${name}/deploys`} className="pill ghost">
                See the log
              </Link>
            )}
            <Link href={`/apps/${name}/settings`} className="pill ghost">
              {app.repo ? 'Settings' : 'Change the image'}
            </Link>
            <button className="pill hot" disabled={busy} onClick={() => run(() => api.deploy(name))}>
              Try again
            </button>
          </div>
        </div>
      )}
      {stage === 'launched' && (
        <div role="status" className="lower">
          <h1 data-clear>{name} is running</h1>
          <p data-clear>Plainship starts it again if it ever stops on its own.</p>
          <div className="row">
            <Link href="/" className="pill ghost">
              All apps
            </Link>
            <Link href={`/apps/${name}`} className="pill hot">
              Open {name}
            </Link>
          </div>
        </div>
      )}
    </Panel>
  )
}

/** Null until GitHub is connected. */
function useRepositories() {
  const [repositories, setRepositories] = useState<Repository[] | null>(null)
  useEffect(() => {
    // Without the list there is still the field, so a problem is no obstacle.
    api
      .github()
      .then((connected) => connected && api.repositories().then(setRepositories))
      .catch(() => {})
  }, [])
  return repositories
}

interface ChoicesProps {
  repositories: Repository[]
  query: string
  onChoose: (name: string) => void
}

/** The repositories that changed last, among the ones that match. */
function Choices({ repositories, query, onChoose }: ChoicesProps) {
  const wanted = query.trim().toLowerCase()
  const found = repositories.filter(({ name }) => name.toLowerCase().includes(wanted)).slice(0, 5)
  return (
    <>
      {found.length > 0 && (
        <div className="row" role="group" aria-label="Your repositories">
          {found.map(({ name }) => (
            <button key={name} type="button" className="pill ghost" onClick={() => onChoose(name)}>
              {name}
            </button>
          ))}
        </div>
      )}
      <p data-clear id="from-hint">
        {found.length > 0
          ? 'Choose one of yours, or enter a public one.'
          : 'None of yours matches. A public repository works too.'}
      </p>
    </>
  )
}

/** The last line of the build, so that a long one does not look stuck. */
function Ticker({ name, id }: { name: string; id: number | undefined }) {
  const line = useDeployLog(name, id).at(-1)
  return (
    <p data-clear className="ticker" aria-hidden="true">
      {line?.text.replace(/^#\d+ (?:[\d.]+ )?/, '').slice(0, 120)}
    </p>
  )
}
