import {
  ArrowCounterClockwiseIcon,
  CheckIcon,
  CopyIcon,
  HourglassIcon,
  PlusIcon,
  ProhibitIcon,
  TrashIcon,
  WarningIcon,
  XIcon,
} from '@phosphor-icons/react'
import { type FormEvent, type ReactNode, useCallback, useEffect, useState } from 'react'
import { Link } from 'wouter'
import {
  type AppBackups,
  type AppDetails,
  type AppStatus,
  type Backup,
  type OtherBackup,
  type Schedule,
  api,
} from '../api'
import { ErrorText, Field, verbatim } from '../form'
import { useAction, useLive } from '../hooks'
import { ago } from '../status'
import { moment } from '../time'
import { bytes } from '../usage'

/** How apps reach a database, and a way to tell one of them. */
export function Connect({ app, details }: { app: AppStatus; details: AppDetails }) {
  const [shown, setShown] = useState(false)
  const [copied, setCopied] = useState(false)
  const url = details.connection ?? ''

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(url)
      setCopied(true)
      setTimeout(() => setCopied(false), 2000)
    } catch {
      // Without HTTPS the browser refuses, so a person copies it.
      setShown(true)
    }
  }
  return (
    <div className="settings">
      <section className="card">
        <h2>Connection</h2>
        <p>
          Apps on this server reach {app.name} at this address. It is not open to the internet.
        </p>
        <div className="secret">
          <input
            className="code"
            type={shown ? 'text' : 'password'}
            value={url}
            aria-label="Address with the password"
            onFocus={(event) => event.target.select()}
            readOnly
            {...verbatim}
          />
          <button className="pill" onClick={() => setShown(!shown)}>
            {shown ? 'Hide' : 'Show'}
          </button>
          <button className="pill dark" onClick={copy}>
            {copied ? <CheckIcon weight="bold" /> : <CopyIcon weight="bold" />}
            {copied ? 'Copied' : 'Copy'}
          </button>
        </div>
      </section>
      <ConnectApp database={app} url={url} />
    </div>
  )
}

function ConnectApp({ database, url }: { database: AppStatus; url: string }) {
  const { overview } = useLive()
  const { busy, error, run } = useAction()
  const [refusal, setRefusal] = useState<string | null>(null)
  const [connected, setConnected] = useState<string | null>(null)
  const apps = overview?.apps.filter(({ kind }) => kind === 'app') ?? []

  const connect = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const name = String(form.get('app'))
    const key = String(form.get('key')).trim()
    setRefusal(null)
    setConnected(null)
    run(async () => {
      const env = await api.env(name)
      const existing = env.find((variable) => variable.key === key)
      if (existing?.value === url) {
        setConnected(name)
      } else if (existing) {
        setRefusal(`${name} already uses ${key} for something else. Choose another name.`)
      } else {
        await api.setEnv(name, [...env, { key, value: url }])
        setConnected(name)
      }
    })
  }
  return (
    <form className="card" onSubmit={connect}>
      <h2>Connect an app</h2>
      {apps.length === 0 ? (
        <p>Once you have an app, you can give it this address here.</p>
      ) : (
        <>
          <p>Adds the address to the environment variables of an app, and restarts it.</p>
          <div className="fields">
            <div className="field">
              <label htmlFor="connect-app">App</label>
              <select id="connect-app" name="app">
                {apps.map(({ name }) => (
                  <option key={name}>{name}</option>
                ))}
              </select>
            </div>
            <Field
              label="Variable"
              name="key"
              defaultValue={database.kind === 'redis' ? 'REDIS_URL' : 'DATABASE_URL'}
              pattern="[A-Za-z_][A-Za-z0-9_]*"
              title="Letters, numbers, and underscores"
              required
              {...verbatim}
            />
          </div>
          <ErrorText text={error ?? refusal} />
          <div className="save">
            <button className="pill dark" disabled={busy}>
              Connect
            </button>
            <small role="status">
              {connected && (
                <>
                  <Link href={`/apps/${connected}`} className="link">
                    {connected}
                  </Link>{' '}
                  knows how to reach {database.name}.
                </>
              )}
            </small>
          </div>
        </>
      )}
    </form>
  )
}

export function Backups({ app }: { app: AppStatus }) {
  const [backups, setBackups] = useState<AppBackups | null>(null)
  const { busy, error, run } = useAction()
  const { name } = app
  const load = useCallback(async () => setBackups(await api.backups(name)), [name])

  // Scheduled ones start on their own, and a restore ends as a deploy.
  const active = backups?.records[0]?.status === 'active'
  useEffect(() => {
    run(load)
    const timer = setInterval(() => load().catch(() => {}), active ? 1500 : 15_000)
    return () => clearInterval(timer)
  }, [run, load, active, app.deploy?.id, app.deploy?.status])

  if (!backups) return error ? <p className="empty">{error}</p> : <div aria-busy="true" />
  const { ready, records, schedule, undo_until } = backups
  const act = (action: () => Promise<void>) =>
    run(async () => {
      await action()
      await load()
    })
  const restore = (key: string) => {
    act(() => api.restore(name, key))
    scrollTo({ top: 0, behavior: 'smooth' })
  }
  const cannotRestore = busy || active || app.state === 'deploying'

  return (
    <div className="settings">
      {undo_until && (
        <section className="card">
          <h2>The replaced data is still here</h2>
          <p>
            A restore keeps what was there before it, until {moment(undo_until)}. You can switch
            between the two.
          </p>
          <button
            className="pill"
            disabled={cannotRestore}
            onClick={() => act(() => api.undoRestore(name))}
          >
            <ArrowCounterClockwiseIcon weight="bold" />
            Switch to the replaced data
          </button>
        </section>
      )}
      {!ready ? (
        <section className="card">
          <h2>Choose where backups go</h2>
          <p>
            They belong outside of this server, so that they survive it. Any S3-compatible storage
            works, like Cloudflare R2, Backblaze B2, or Amazon S3.
          </p>
          <Link href="/settings" className="pill dark">
            Open settings
          </Link>
        </section>
      ) : (
        <section className="card">
          <div className="card-head">
            <h2>{summary(records)}</h2>
            {active ? (
              <button
                className="pill"
                disabled={busy}
                onClick={() => act(() => api.cancelBackup(name))}
              >
                Cancel
              </button>
            ) : (
              <button
                className="pill dark"
                disabled={cannotRestore}
                onClick={() => act(() => api.backUp(name))}
              >
                Back up now
              </button>
            )}
          </div>
          <p>Plainship restores backups into an empty copy, to prove that they work.</p>
        </section>
      )}
      <ErrorText text={error} />
      {records.length > 0 && (
        <ol className="list" aria-label="Backups">
          {records.map((record) => (
            <Item
              key={record.id}
              app={app}
              mark={record.test_error ? 'untrusted' : record.status}
              title={capitalize(moment(record.started_at))}
              about={aboutRecord(record)}
              onRestore={record.key && ready ? () => restore(record.key!) : null}
              disabled={cannotRestore}
            />
          ))}
        </ol>
      )}
      {ready && (
        <>
          <Plan app={app} schedule={schedule} onSaved={load} />
          <Others app={app} onRestore={restore} disabled={cannotRestore} />
        </>
      )}
    </div>
  )
}

const capitalize = (text: string) => text[0]!.toUpperCase() + text.slice(1)

function summary([newest, ...older]: Backup[]): string {
  if (!newest) return 'No backups yet'
  if (newest.status === 'active') return 'Backing up'
  const good = [newest, ...older].find(({ status, test_error }) => {
    return status === 'succeeded' && !test_error
  })
  return good ? `Backed up ${ago(good.started_at)}` : 'No good backup yet'
}

function aboutRecord(record: Backup): string {
  if (record.status === 'active') return record.key ? 'Testing it' : 'Copying the data'
  if (record.status === 'canceled') return 'Canceled'
  if (record.status === 'failed') return `Failed. ${record.error}`
  const size = record.size === null ? null : bytes(record.size)
  if (record.test_error) return `${size}. It did not work in a test. ${record.test_error}`
  const tested = record.tested_at ? 'restored in a test' : 'not tested'
  return [record.contents, size, tested].filter(Boolean).join(', ')
}

const MARKS: Record<Backup['status'] | 'untrusted', ReactNode> = {
  active: <HourglassIcon weight="bold" />,
  succeeded: <CheckIcon weight="bold" />,
  untrusted: <WarningIcon weight="bold" />,
  failed: <XIcon weight="bold" />,
  canceled: <ProhibitIcon weight="bold" />,
}

interface ItemProps {
  app: AppStatus
  mark: keyof typeof MARKS
  title: string
  about: string
  onRestore: (() => void) | null
  disabled: boolean
}

function Item({ app, mark, title, about, onRestore, disabled }: ItemProps) {
  const [confirming, setConfirming] = useState(false)
  return (
    <li className="deploy">
      <span className={`mark ${mark}`} aria-hidden="true">
        {MARKS[mark]}
      </span>
      <div>
        <strong>{title}</strong>
        <small>{confirming ? `Replace what ${app.name} has now with this backup?` : about}</small>
      </div>
      {onRestore &&
        (confirming ? (
          <div className="row end">
            <button
              className="pill danger"
              disabled={disabled}
              onClick={() => {
                setConfirming(false)
                onRestore()
              }}
            >
              Yes, restore it
            </button>
            <button className="pill" onClick={() => setConfirming(false)} autoFocus>
              Keep it as it is
            </button>
          </div>
        ) : (
          <div className="row end">
            <button
              className="pill"
              disabled={disabled}
              aria-label={`Restore ${title}`}
              onClick={() => setConfirming(true)}
            >
              Restore
            </button>
          </div>
        ))}
    </li>
  )
}

const EVERY: [number, string][] = [
  [1, 'Every hour'],
  [6, 'Every 6 hours'],
  [24, 'Every day'],
  [168, 'Every week'],
  [0, 'Never'],
]
const DAY = 24 * 60

/** The server counts in UTC, and people do not. */
const inMinutes = (minute: number) => (minute + DAY) % DAY
const offset = () => new Date().getTimezoneOffset()
const toLocalTime = (minute: number) => {
  const local = inMinutes(minute - offset())
  return [Math.floor(local / 60), local % 60].map((n) => String(n).padStart(2, '0')).join(':')
}
const toUtcMinute = (time: string) => {
  const [hours, minutes] = time.split(':').map(Number) as [number, number]
  return inMinutes(hours * 60 + minutes + offset())
}

interface PlanProps {
  app: AppStatus
  schedule: Schedule
  onSaved: () => Promise<void>
}

function Plan({ app, schedule, onSaved }: PlanProps) {
  const { busy, error, run } = useAction()
  const [every, setEvery] = useState(schedule.every_hours)
  const [saved, setSaved] = useState(false)
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const time = form.get('time')
    setSaved(false)
    run(async () => {
      await api.setSchedule(app.name, {
        every_hours: every,
        at_minute: time ? toUtcMinute(String(time)) : schedule.at_minute,
        keep: Number(form.get('keep') ?? schedule.keep),
        pause: app.kind === 'app' ? form.has('pause') : schedule.pause,
      })
      await onSaved()
      setSaved(true)
    })
  }
  return (
    <form className="card" onSubmit={save} onChange={() => setSaved(false)}>
      <h2>Schedule</h2>
      <div className="fields thirds">
        <div className="field">
          <label htmlFor="every">Back up</label>
          <select
            id="every"
            value={every}
            onChange={(event) => setEvery(Number(event.target.value))}
          >
            {EVERY.map(([hours, label]) => (
              <option key={hours} value={hours}>
                {label}
              </option>
            ))}
          </select>
        </div>
        {every >= 24 && (
          <Field
            label="At"
            name="time"
            type="time"
            defaultValue={toLocalTime(schedule.at_minute)}
            required
          />
        )}
        {every > 0 && (
          <Field
            label="Keep the last"
            name="keep"
            type="number"
            min={1}
            max={1000}
            defaultValue={schedule.keep}
            required
          />
        )}
      </div>
      {app.kind === 'app' && (
        <label className="check">
          <input type="checkbox" name="pause" defaultChecked={schedule.pause} />
          Pause the app while its files are copied, so that none changes halfway
        </label>
      )}
      <ErrorText text={error} />
      <div className="save">
        <button className="pill dark" disabled={busy}>
          Save
        </button>
        <small role="status">{saved && 'Saved.'}</small>
      </div>
    </form>
  )
}

interface OthersProps {
  app: AppStatus
  onRestore: (key: string) => void
  disabled: boolean
}

/** What another server left, or an app that was deleted. */
function Others({ app, onRestore, disabled }: OthersProps) {
  const [others, setOthers] = useState<OtherBackup[] | null>(null)
  const { busy, error, run } = useAction()
  return (
    <>
      <section className="card">
        <h2>Backups from somewhere else</h2>
        <p>
          The same storage can have backups of another server, or of something you deleted. They can
          be restored here too.
        </p>
        <ErrorText text={error} />
        <div className="save">
          <button
            className="pill"
            disabled={busy}
            onClick={() => run(async () => setOthers(await api.otherBackups(app.name)))}
          >
            {busy ? 'Looking' : 'Look for them'}
          </button>
          <small role="status">{others?.length === 0 && 'There are no others.'}</small>
        </div>
      </section>
      {others && others.length > 0 && (
        <ol className="list" aria-label="Backups from somewhere else">
          {others.map(({ key, app: from, at, size }) => (
            <Item
              key={key}
              app={app}
              mark="succeeded"
              title={`${from}, ${moment(Date.parse(at) / 1000)}`}
              about={bytes(size)}
              onRestore={() => onRestore(key)}
              disabled={disabled}
            />
          ))}
        </ol>
      )}
    </>
  )
}

interface FoldersProps {
  app: AppStatus
  details: AppDetails
  refresh: () => void
}

export function Folders({ app, details, refresh }: FoldersProps) {
  const { busy, error, run } = useAction()
  const [paths, setPaths] = useState(details.folders)
  const wanted = paths.map((path) => path.trim()).filter(Boolean)
  const changed = JSON.stringify(wanted) !== JSON.stringify(details.folders)
  const removed = details.folders.filter((path) => !wanted.includes(path))

  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (await run(() => api.setFolders(app.name, wanted))) refresh()
  }
  return (
    <form className="card" onSubmit={save}>
      <h2>Folders to keep</h2>
      <p>
        A new version starts from its image, and loses what the app wrote. What is in these folders
        stays, and can be backed up.
      </p>
      {paths.length > 0 && (
        <ul className="variables folders">
          {paths.map((path, index) => (
            <li key={index}>
              <input
                className="code"
                value={path}
                onChange={(event) =>
                  setPaths(paths.map((old, i) => (i === index ? event.target.value : old)))
                }
                placeholder="/app/uploads"
                aria-label={`Folder ${index + 1}`}
                {...verbatim}
              />
              <button
                type="button"
                className="pill icon"
                onClick={() => setPaths(paths.filter((_, i) => i !== index))}
                aria-label={`Remove ${path || `folder ${index + 1}`}`}
                title="Remove"
              >
                <TrashIcon weight="bold" />
              </button>
            </li>
          ))}
        </ul>
      )}
      <button type="button" className="pill" onClick={() => setPaths([...paths, ''])}>
        <PlusIcon weight="bold" />
        Add folder
      </button>
      <ErrorText text={error} />
      <div className="save">
        <button className="pill dark" disabled={busy || !changed || app.state === 'deploying'}>
          Save
        </button>
        <small>
          {removed.length > 0
            ? `The files in ${removed.join(', ')} are deleted after 3 days, unless you add it again.`
            : 'With folders, the app stops for a moment on every deploy, because two versions must not write to them at once.'}
        </small>
      </div>
    </form>
  )
}
