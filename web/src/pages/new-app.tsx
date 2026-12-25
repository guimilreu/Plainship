import { RocketLaunchIcon, SquaresFourIcon } from '@phosphor-icons/react'
import { type FormEvent, useCallback, useEffect, useState } from 'react'
import { Link } from 'wouter'
import { type Repository, api } from '../api'
import { DATABASES, type Database } from '../databases'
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

/** `https://github.com/Acme/Shop.git` and `acme/shop` are the same. */
const sameRepository = (a: string, b: string) => {
  const [first, second] = [a, b].map((text) =>
    text
      .trim()
      .toLowerCase()
      .replace(/^(https?:\/\/(www\.)?github\.com\/|git@github\.com:|github\.com\/)/, '')
      .replace(/(\.git)?\/*$/, ''),
  )
  return first === second
}

type Stage = 'what' | 'name' | 'launching' | 'launched'
type Kind = 'repository' | 'image' | 'database'

export function NewApp() {
  const { overview } = useLive()
  const { busy, error, run, forget } = useAction()
  const [stage, setStage] = useState<Stage>('what')
  const [kind, setKind] = useState<Kind>('repository')
  const [from, setFrom] = useState('')
  const [branch, setBranch] = useState('')
  const [directory, setDirectory] = useState('')
  const [database, setDatabase] = useState<Database>('postgres')
  const [version, setVersion] = useState('')
  const { isConnected, repositories, problem } = useRepositories()
  const [name, setName] = useState('')
  const [memoryMb, setMemoryMb] = useState(512)
  useTitle('New app')

  const app = overview?.apps.find((app) => app.name === name)
  const taken = stage === 'name' && app !== undefined
  const failed = stage === 'launching' && app?.state !== 'running' && app?.state !== 'deploying'

  // The other options would be refused.
  const least = kind === 'database' ? DATABASES[database].leastMemory : 0
  const choose = (from: string) => {
    setFrom(from)
    setName(suggestName(from))
    setStage('name')
  }
  const launch = async (event: FormEvent) => {
    event.preventDefault()
    const known = repositories?.find(({ name }) => sameRepository(name, from))
    const source = {
      repository: {
        repo: from,
        branch,
        root_dir: directory,
        installation_id: known?.installation_id,
      },
      image: { image: from },
      database: { database, version },
    }[kind]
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
            {kind === 'database' ? (
              'What are we launching?'
            ) : (
              <label htmlFor="from">What are we launching?</label>
            )}
          </h1>
          <fieldset className="segments">
            <legend className="visually-hidden">Where it comes from</legend>
            {(['repository', 'image', 'database'] as const).map((k) => (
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
                {{ repository: 'GitHub', image: 'Docker image', database: 'Database' }[k]}
              </label>
            ))}
          </fieldset>
          {kind === 'database' ? (
            <div className="row" role="group" aria-label="Databases">
              {(Object.keys(DATABASES) as Database[]).map((key) => {
                const { label, icon: Icon, versions } = DATABASES[key]
                return (
                  <button
                    key={key}
                    type="button"
                    className="pill ghost"
                    onClick={() => {
                      setDatabase(key)
                      setVersion(versions[0]!)
                      setMemoryMb((mb) => Math.max(mb, DATABASES[key].leastMemory))
                      choose(key)
                    }}
                  >
                    <Icon weight="fill" />
                    {label}
                  </button>
                )
              })}
            </div>
          ) : (
            <input
              id="from"
              key={kind}
              className="entry"
              value={from}
              onChange={(event) => setFrom(event.target.value)}
              aria-describedby="from-hint"
              placeholder={
                { repository: 'owner/name', image: 'nginx or ghcr.io/user/app:1.2' }[kind]
              }
              required
              autoFocus
              {...verbatim}
            />
          )}
          {kind === 'repository' && repositories ? (
            <Choices repositories={repositories} query={from} onChoose={choose} />
          ) : (
            <p data-clear id="from-hint">
              {kind === 'database' ? (
                'It gets its own password, and backups that are tested.'
              ) : kind === 'image' ? (
                'Enter the name of a public Docker image.'
              ) : isConnected ? (
                (problem ?? 'Looking for your repositories. You can enter one too.')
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
            {kind !== 'database' && <button className="pill hot">Continue</button>}
          </div>
          <Link href="/catalog" className="pill ghost">
            <SquaresFourIcon weight="fill" />
            Or choose a ready-made app
          </Link>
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
            {MEMORY.filter((mb) => mb >= least).map((mb) => (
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
          {kind === 'database' && (
            <fieldset className="segments">
              <legend className="visually-hidden">Version of {DATABASES[database].label}</legend>
              <span aria-hidden="true">Version</span>
              {DATABASES[database].versions.map((v) => (
                <label key={v}>
                  <input
                    type="radio"
                    name="version"
                    checked={version === v}
                    onChange={() => setVersion(v)}
                  />
                  {v}
                </label>
              ))}
            </fieldset>
          )}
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
            <button type="button" className="pill ghost" onClick={() => {
                forget()
                setStage('what')
              }}>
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
            {app.kind === 'app' && (
              <Link href={`/apps/${name}/settings`} className="pill ghost">
                {app.repo ? 'Settings' : 'Change the image'}
              </Link>
            )}
            <button className="pill hot" disabled={busy} onClick={() => run(() => api.retry(name))}>
              Try again
            </button>
          </div>
          {error && (
            <p data-clear className="problem">
              {error}
            </p>
          )}
        </div>
      )}
      {stage === 'launched' && (
        <div role="status" className="lower">
          <h1 data-clear>{name} is running</h1>
          <p data-clear>
            {kind === 'database'
              ? 'Plainship starts it again if it ever stops on its own.'
              : 'Give it a domain, and everyone can visit it.'}
          </p>
          <div className="row">
            {kind === 'database' ? (
              <Link href="/" className="pill ghost">
                All apps
              </Link>
            ) : (
              <Link href={`/apps/${name}/domains`} className="pill ghost">
                Add a domain
              </Link>
            )}
            <Link href={`/apps/${name}`} className="pill hot">
              Open {name}
            </Link>
          </div>
        </div>
      )}
    </Panel>
  )
}

/** The repositories that GitHub lets this panel read. */
function useRepositories() {
  const [isConnected, setConnected] = useState(false)
  const [repositories, setRepositories] = useState<Repository[] | null>(null)
  const [problem, setProblem] = useState<string | null>(null)
  useEffect(() => {
    const load = async () => {
      if (!(await api.github())) return
      setConnected(true)
      setRepositories(await api.repositories())
    }
    // Without the list there is still the field, so a problem is no obstacle.
    load().catch((err: Error) =>
      setProblem(`${err.message} You can still enter the name of a repository.`),
    )
  }, [])
  return { isConnected, repositories, problem }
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
  const line = useDeployLog(name, id)?.at(-1)
  return (
    <p data-clear className="ticker" aria-hidden="true">
      {line?.text.replace(/^#\d+ (?:[\d.]+ )?/, '').slice(0, 120)}
    </p>
  )
}
