import {
  ArrowLeftIcon,
  ArrowSquareOutIcon,
  BellRingingIcon,
  BookmarkSimpleIcon,
  ChartBarIcon,
  ChartLineUpIcon,
  ChatsCircleIcon,
  CheckIcon,
  CheckSquareIcon,
  CloudIcon,
  CookingPotIcon,
  CopyIcon,
  CubeIcon,
  FilePdfIcon,
  FlowArrowIcon,
  GhostIcon,
  GitBranchIcon,
  type Icon,
  MagnifyingGlassIcon,
  NewspaperIcon,
  NotebookIcon,
  PaperPlaneTiltIcon,
  PenNibIcon,
  PiggyBankIcon,
  RocketLaunchIcon,
  RssIcon,
  ScribbleIcon,
  TableIcon,
  UsersThreeIcon,
  VaultIcon,
} from '@phosphor-icons/react'
import { type FormEvent, type ReactNode, useCallback, useEffect, useState } from 'react'
import { Link } from 'wouter'
import { type AppStatus, type Installation, type Offer, type Variable, api } from '../api'
import { toDomain } from '../domain'
import { ErrorText, Field, verbatim } from '../form'
import { scrollToTop, useAction, useLive, useTitle } from '../hooks'
import { Panel, type Pose } from '../panel'
import { STEPS, colorOf, memory } from '../status'
import './catalog.css'

const CATEGORIES: Record<string, string> = {
  websites: 'Websites',
  files: 'Files',
  productivity: 'Productivity',
  communication: 'Communication',
  data: 'Data',
  tools: 'Tools',
}

const ICONS: Record<string, Icon> = {
  wordpress: NewspaperIcon,
  ghost: GhostIcon,
  directus: PenNibIcon,
  nextcloud: CloudIcon,
  'stirling-pdf': FilePdfIcon,
  vaultwarden: VaultIcon,
  actual: PiggyBankIcon,
  memos: NotebookIcon,
  vikunja: CheckSquareIcon,
  mealie: CookingPotIcon,
  linkding: BookmarkSimpleIcon,
  freshrss: RssIcon,
  campfire: ChatsCircleIcon,
  listmonk: PaperPlaneTiltIcon,
  umami: UsersThreeIcon,
  matomo: ChartLineUpIcon,
  metabase: ChartBarIcon,
  nocodb: TableIcon,
  n8n: FlowArrowIcon,
  'uptime-kuma': BellRingingIcon,
  gitea: GitBranchIcon,
  excalidraw: ScribbleIcon,
}

const DATABASES: Record<string, string> = {
  postgres: 'PostgreSQL',
  redis: 'Redis',
  mysql: 'MySQL',
  mariadb: 'MariaDB',
  mongodb: 'MongoDB',
}

function OfferIcon({ offer }: { offer: Offer }) {
  const Icon = ICONS[offer.id] ?? CubeIcon
  return (
    <span className="app-icon" style={{ background: colorOf(offer.id) }}>
      <Icon weight="fill" />
    </span>
  )
}

function useCatalog() {
  const [offers, setOffers] = useState<Offer[] | null>(null)
  const { error, run } = useAction()
  useEffect(() => {
    run(async () => setOffers(await api.catalog()))
  }, [run])
  return { offers, error }
}

export function Catalog() {
  const { offers, error } = useCatalog()
  const [query, setQuery] = useState('')
  const [category, setCategory] = useState<string | null>(null)
  useTitle('Ready-made apps')

  const wanted = query.trim().toLowerCase()
  const found = offers?.filter(
    (offer) =>
      (category === null || offer.category === category) &&
      `${offer.name} ${offer.description} ${CATEGORIES[offer.category]}`
        .toLowerCase()
        .includes(wanted),
  )
  const choice = (key: string | null, label: string) => (
    <button
      key={key}
      type="button"
      className={category === key ? 'pill dark' : 'pill'}
      aria-pressed={category === key}
      onClick={() => setCategory(key)}
    >
      {label}
    </button>
  )
  return (
    <>
      <Link href="/new" className="pill back">
        <ArrowLeftIcon weight="bold" />
        New app
      </Link>
      <div className="catalog below">
        <h1>What would you like to run?</h1>
        <div className="find">
          <label>
            <MagnifyingGlassIcon weight="bold" />
            <span className="visually-hidden">Search ready-made apps</span>
            <input
              type="search"
              placeholder="Search by name or by what it does"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
        </div>
        <div className="row" role="group" aria-label="Categories">
          {choice(null, 'All')}
          {Object.entries(CATEGORIES)
            .filter(([key]) => offers?.some((offer) => offer.category === key))
            .map(([key, label]) => choice(key, label))}
        </div>
        <ErrorText text={error} />
        {!found && !error && (
          <div className="grid" aria-busy="true">
            {[0, 1, 2, 3, 4, 5].map((n) => (
              <div key={n} className="tile skeleton" />
            ))}
          </div>
        )}
        {found?.length === 0 && (
          <p className="empty" role="status">
            Nothing here matches. Anything with a public Docker image also runs from{' '}
            <Link href="/new" className="link">
              New app
            </Link>
            .
          </p>
        )}
        {found && found.length > 0 && (
          <ul className="grid">
            {found.map((offer) => (
              <li key={offer.id}>
                <Link href={`/catalog/${offer.id}`} className="tile">
                  <OfferIcon offer={offer} />
                  <span>
                    <strong>{offer.name}</strong>
                    <small>{CATEGORIES[offer.category]}</small>
                  </span>
                  <p>{offer.description}</p>
                </Link>
              </li>
            ))}
          </ul>
        )}
      </div>
    </>
  )
}

export function Install({ id }: { id: string }) {
  const { offers, error } = useCatalog()
  const offer = offers?.find((offer) => offer.id === id)
  useTitle(offer?.name ?? 'Ready-made apps')
  return (
    <>
      <Link href="/catalog" className="pill back">
        <ArrowLeftIcon weight="bold" />
        Ready-made apps
      </Link>
      {offer ? (
        <Installer offer={offer} />
      ) : (
        <Panel pose="parked">
          <h1 data-clear className={offers || error ? undefined : 'visually-hidden'}>
            {error ? 'The catalog did not open' : offers ? `There is no ${id} here` : 'Loading'}
          </h1>
          {error && <p data-clear>{error}</p>}
        </Panel>
      )}
    </>
  )
}

/** What the server is doing, for someone who has nothing else to look at. */
function describe({ step, database_step }: Installation, offer: Offer): string {
  if (step === 'database') {
    return `First its database. ${database_step ? STEPS[database_step] : 'Getting ready'}`
  }
  const doing = step ? STEPS[step] : 'Getting ready'
  return offer.database ? `Its database is ready. ${doing}` : doing
}

function Installer({ offer }: { offer: Offer }) {
  const { busy, error, run } = useAction()
  const [stage, setStage] = useState<'form' | 'launching' | 'launched'>('form')
  const [name, setName] = useState(offer.id)
  const [domain, setDomain] = useState('')
  const [values, setValues] = useState<Record<string, string>>({})
  const [progress, setProgress] = useState<Installation | null>(null)
  const launched = useCallback(() => setStage('launched'), [])

  const status = progress?.status
  useEffect(() => {
    if (stage !== 'launching' || status === 'succeeded' || status === 'failed') return
    const timer = setInterval(async () => {
      try {
        setProgress(await api.installation(name))
      } catch {
        // The panel may be away for a moment, and the server goes on anyway.
      }
    }, 1000)
    return () => clearInterval(timer)
  }, [stage, status, name])

  const launch = async (event: FormEvent) => {
    event.preventDefault()
    setProgress(null)
    const address = domain.trim() && toDomain(domain)
    if (await run(() => api.install(offer.id, name, address, values))) {
      setStage('launching')
      scrollToTop()
    }
  }

  const failed = stage === 'launching' && status === 'failed'
  let pose: Pose = 'waiting'
  if (stage === 'launched') pose = 'gone'
  else if (failed) pose = 'crashed'
  else if (status === 'succeeded') pose = 'launching'
  else if (stage === 'launching') pose = 'warming'

  let message: ReactNode
  if (stage === 'form') {
    message = (
      <div>
        <h1 data-clear>{offer.name}</h1>
        <p data-clear>{offer.description}</p>
        <a className="pill ghost" href={offer.url} target="_blank" rel="noreferrer">
          <ArrowSquareOutIcon weight="bold" />
          About {offer.name}
        </a>
      </div>
    )
  } else if (failed) {
    message = (
      <div role="alert">
        <h1 data-clear>{name} did not launch</h1>
        <p data-clear>{progress?.error}</p>
        <p data-clear className="small">
          Everything it had created was removed, so you can try again.
        </p>
      </div>
    )
  } else if (stage === 'launching') {
    message = (
      <div>
        <h1 data-clear>Launching {name}</h1>
        <p data-clear role="status">
          {progress ? describe(progress, offer) : 'Getting ready'}
        </p>
        <p data-clear className="small">
          The first time takes a few minutes. It goes on if you leave this page.
        </p>
      </div>
    )
  } else {
    message = (
      <div role="status" className="lower">
        <h1 data-clear>{name} is running</h1>
        <p data-clear>There is a little more to do before you can use it.</p>
        <div className="row">
          <Link href={`/apps/${name}`} className="pill hot">
            See what to do now
          </Link>
        </div>
      </div>
    )
  }

  return (
    <>
      <Panel pose={pose} centered onLaunched={launched}>
        {message}
      </Panel>
      {(stage === 'form' || failed) && (
        <div className="below">
          <div className="sheet settings">
            {failed && progress && progress.log.length > 0 && (
              <section className="card">
                <h2>The last thing it said</h2>
                <p className="code">
                  {progress.log.map((line, index) => (
                    <span key={index}>
                      {line}
                      <br />
                    </span>
                  ))}
                </p>
              </section>
            )}
            <form className="card" onSubmit={launch}>
              <h2>{failed ? 'Try again' : `Get your own ${offer.name}`}</h2>
              <Field
                label="Name"
                hint="Lowercase letters, numbers, and hyphens."
                value={name}
                onChange={(event) => setName(event.target.value)}
                maxLength={offer.database ? 29 : 32}
                required
                {...verbatim}
              />
              <Field
                label={offer.needs_domain ? 'Domain' : 'Domain, if you have one'}
                hint={
                  offer.needs_domain
                    ? `Create a DNS record that points it to this server. ${offer.name} has to know its address from the start.`
                    : 'Create a DNS record that points it to this server. You can also add it later, and until then nobody can open the app.'
                }
                value={domain}
                onChange={(event) => setDomain(event.target.value)}
                placeholder={`${offer.id}.example.com`}
                required={offer.needs_domain}
                {...verbatim}
              />
              {offer.questions.map(({ key, label, hint, kind }) => (
                <Field
                  key={key}
                  label={label}
                  hint={hint}
                  type={kind}
                  value={values[key] ?? ''}
                  onChange={(event) => setValues({ ...values, [key]: event.target.value })}
                  required
                />
              ))}
              <Needs offer={offer} />
              <ErrorText text={error} />
              <button className="pill dark" disabled={busy}>
                <RocketLaunchIcon weight="fill" />
                Launch
              </button>
            </form>
          </div>
        </div>
      )}
    </>
  )
}

function Needs({ offer }: { offer: Offer }) {
  const { overview } = useLive()
  const { database, memory_mb } = offer
  const total = memory_mb + (database?.memory_mb ?? 0)
  const usage = overview?.usage
  const free = usage && Math.max(0, Math.floor((usage.memory_limit - usage.memory) / 2 ** 20))
  return (
    <p>
      It can use up to {memory(memory_mb)} of memory
      {database &&
        `, and gets a ${DATABASES[database.kind]} database with up to ${memory(database.memory_mb)}`}
      .{offer.login?.password_in && ' Its first password is made for you.'}
      {typeof free === 'number' && free < total && (
        <>
          {' '}
          <strong>This server only has {memory(free)} free, so it may not work well.</strong>
        </>
      )}
    </p>
  )
}

/** What a person has to do after the first launch, until they say it is done. */
export function FirstSteps({ app, id }: { app: AppStatus; id: string }) {
  const { overview } = useLive()
  const { busy, error, run } = useAction()
  const [offer, setOffer] = useState<Offer>()
  const [env, setEnv] = useState<Variable[]>([])
  useEffect(() => {
    run(async () => {
      const [offers, env] = await Promise.all([api.catalog(), api.env(app.name)])
      setEnv(env)
      setOffer(offers.find((offer) => offer.id === id))
    })
  }, [app.name, id, run])
  if (!offer) return <ErrorText text={error} />

  const { login, open, after, address_in } = offer
  const saved = (key: string | null | undefined) => env.find((v) => v.key === key)?.value
  const user = login?.user ?? saved(login?.user_in)
  const password = login?.password ?? saved(login?.password_in)
  const [domain] = app.domains
  const database = overview?.apps.find(({ name }) => name === `${app.name}-db`)
  return (
    <section className="card first-steps">
      <h2>What to do now</h2>
      <ol>
        {!domain && (
          <li>
            <Link href={`/apps/${app.name}/domains`} className="link">
              Give it a domain
            </Link>
            , because nobody can open it without one.
          </li>
        )}
        {after.map((text) => (
          <li key={text}>{text}</li>
        ))}
      </ol>
      {(user || password) && (
        <dl>
          {user && (
            <div>
              <dt>User</dt>
              <dd className="code">{user}</dd>
            </div>
          )}
          {password && (
            <div>
              <dt>Password</dt>
              <dd>
                <Password value={password} />
              </dd>
            </div>
          )}
        </dl>
      )}
      {(database || address_in.length > 0) && (
        <small>
          {database && (
            <>
              Its data is in the database{' '}
              <Link href={`/apps/${database.name}`} className="link">
                {database.name}
              </Link>
              , which has backups of its own.{' '}
            </>
          )}
          {address_in.length > 0 &&
            `If you change the domain, also change it in Environment, in ${address_in.join(', ')}.`}
        </small>
      )}
      <ErrorText text={error} />
      <div className="row">
        {domain && (
          <a
            className="pill dark"
            href={`https://${domain}${open ?? ''}`}
            target="_blank"
            rel="noreferrer"
          >
            <ArrowSquareOutIcon weight="bold" />
            Open {offer.name}
          </a>
        )}
        <button
          className="pill"
          disabled={busy}
          onClick={() => run(() => api.dismissSteps(app.name))}
        >
          <CheckIcon weight="bold" />
          Done, hide this
        </button>
      </div>
    </section>
  )
}

function Password({ value }: { value: string }) {
  const [shown, setShown] = useState(false)
  const [copied, setCopied] = useState(false)
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      setTimeout(() => setCopied(false), 2000)
    } catch {
      // Without HTTPS the browser refuses, so a person copies it.
      setShown(true)
    }
  }
  return (
    <div className="secret">
      <input
        className="code"
        type={shown ? 'text' : 'password'}
        value={value}
        aria-label="First password"
        onFocus={(event) => event.target.select()}
        readOnly
        {...verbatim}
      />
      <button type="button" className="pill" onClick={() => setShown(!shown)}>
        {shown ? 'Hide' : 'Show'}
      </button>
      <button type="button" className="pill" onClick={copy}>
        {copied ? <CheckIcon weight="bold" /> : <CopyIcon weight="bold" />}
        {copied ? 'Copied' : 'Copy'}
      </button>
    </div>
  )
}
