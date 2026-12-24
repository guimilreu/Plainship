import { ArrowSquareOutIcon, PlusIcon, TrashIcon } from '@phosphor-icons/react'
import { type ClipboardEvent, type FormEvent, useEffect, useState } from 'react'
import { useLocation } from 'wouter'
import { type AppDetails, type AppStatus, type Source, type Variable, api } from '../api'
import { toDomain } from '../domain'
import { ErrorText, Field, verbatim } from '../form'
import { useAction } from '../hooks'
import { Folders } from './app-data'

interface Props {
  app: AppStatus
  details: AppDetails
  refresh: () => void
}

/** What happens to the running app when something is saved. */
function applied(app: AppStatus): string {
  if (app.state === 'stopped') return 'It takes effect when you start it.'
  if (app.folders.length > 0) return `Saving restarts ${app.name}, which takes a few seconds.`
  return 'Saving replaces the running version, without downtime if it has a domain.'
}

export function Domains({ app, details, refresh }: Props) {
  const { busy, error, run } = useAction()
  const [domain, setDomain] = useState('')
  const waiting = details.domains.some(({ ready }) => !ready)

  // Certificates arrive on their own, usually within a minute.
  useEffect(() => {
    if (!waiting) return
    const timer = setInterval(refresh, 3000)
    return () => clearInterval(timer)
  }, [waiting, refresh])

  const add = async (event: FormEvent) => {
    event.preventDefault()
    if (await run(() => api.addDomain(app.name, toDomain(domain)))) setDomain('')
    refresh()
  }
  const remove = async (name: string) => {
    await run(() => api.removeDomain(app.name, name))
    refresh()
  }

  return (
    <div className="settings">
      {details.domains.length > 0 && (
        <ul className="list">
          {details.domains.map(({ name, ready }) => (
            <li key={name}>
              <div>
                <strong>{name}</strong>
                <small>
                  {ready
                    ? 'Secured with HTTPS'
                    : `Waiting for its certificate. Point the DNS of ${name} to this server.`}
                </small>
              </div>
              {ready && (
                <a
                  className="pill icon"
                  href={`https://${name}`}
                  target="_blank"
                  rel="noreferrer"
                  aria-label={`Open ${name}`}
                  title={`Open ${name}`}
                >
                  <ArrowSquareOutIcon weight="bold" />
                </a>
              )}
              <button
                className="pill icon"
                disabled={busy}
                onClick={() => remove(name)}
                aria-label={`Remove ${name}`}
                title={`Remove ${name}`}
              >
                <TrashIcon weight="bold" />
              </button>
            </li>
          ))}
        </ul>
      )}
      <form className="card" onSubmit={add}>
        <h2>{details.domains.length > 0 ? 'Add another domain' : 'Give it a domain'}</h2>
        <Field
          label="Domain"
          hint="Create a DNS record that points it to this server. Plainship gets the HTTPS certificate and renews it."
          value={domain}
          onChange={(event) => setDomain(event.target.value)}
          placeholder="shop.example.com"
          required
          {...verbatim}
        />
        <ErrorText text={error} />
        <button className="pill dark" disabled={busy}>
          Add domain
        </button>
      </form>
    </div>
  )
}

/** Reads the lines of a `.env` file. */
export function parseEnv(text: string): Variable[] {
  return text.split(/\r?\n/).flatMap((line) => {
    const match = /^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*?)\s*$/.exec(line)
    if (!match) return []
    const [, key, raw] = match as unknown as [string, string, string]
    const quoted = /^(["'])(.*)\1$/.exec(raw)
    return [{ key, value: quoted ? quoted[2]! : raw.replace(/\s+#.*$/, '') }]
  })
}

export function Environment({ app }: { app: AppStatus }) {
  const [saved, setSaved] = useState<Variable[] | null>(null)
  const [variables, setVariables] = useState<Variable[]>([])
  const [revealed, setRevealed] = useState(false)
  const { busy, error, run } = useAction()

  useEffect(() => {
    run(async () => {
      const env = await api.env(app.name)
      setSaved(env)
      setVariables(env.length > 0 ? env : [{ key: '', value: '' }])
    })
  }, [app.name, run])

  const change = (index: number, part: Partial<Variable>) =>
    setVariables(variables.map((v, i) => (i === index ? { ...v, ...part } : v)))

  const paste = (event: ClipboardEvent, index: number) => {
    const pasted = parseEnv(event.clipboardData.getData('text'))
    if (pasted.length === 0) return
    event.preventDefault()
    const keys = new Set(pasted.map(({ key }) => key))
    const kept = variables.filter(({ key }, i) => i !== index && key && !keys.has(key))
    setVariables([...kept, ...pasted])
  }

  const wanted = variables.filter(({ key, value }) => key || value)
  const changed = saved !== null && JSON.stringify(wanted) !== JSON.stringify(saved)
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (await run(() => api.setEnv(app.name, wanted))) setSaved(wanted)
  }

  if (!saved) return error ? <p className="empty">{error}</p> : <div aria-busy="true" />
  return (
    <form className="card" onSubmit={save}>
      <div className="card-head">
        <h2>Environment variables</h2>
        <button type="button" className="pill" onClick={() => setRevealed(!revealed)}>
          {revealed ? 'Hide values' : 'Show values'}
        </button>
      </div>
      <p>
        Stored encrypted. You can paste a whole .env file into a name.
        {app.repo && ' If your build uses them too, deploy again after saving.'}
      </p>
      <ul className="variables">
        {variables.map(({ key, value }, index) => (
          <li key={index}>
            <input
              className="code"
              value={key}
              onChange={(event) => change(index, { key: event.target.value })}
              onPaste={(event) => paste(event, index)}
              placeholder="NAME"
              aria-label={`Name of variable ${index + 1}`}
              autoCapitalize="none"
              autoComplete="off"
              spellCheck={false}
            />
            <input
              className="code"
              type={revealed ? 'text' : 'password'}
              value={value}
              onChange={(event) => change(index, { value: event.target.value })}
              placeholder="value"
              aria-label={`Value of ${key || `variable ${index + 1}`}`}
              autoComplete="off"
              spellCheck={false}
            />
            <button
              type="button"
              className="pill icon"
              onClick={() => setVariables(variables.filter((_, i) => i !== index))}
              aria-label={`Remove ${key || `variable ${index + 1}`}`}
              title="Remove"
            >
              <TrashIcon weight="bold" />
            </button>
          </li>
        ))}
      </ul>
      <button
        type="button"
        className="pill"
        onClick={() => setVariables([...variables, { key: '', value: '' }])}
      >
        <PlusIcon weight="bold" />
        Add variable
      </button>
      <ErrorText text={error} />
      <SaveRow app={app} disabled={busy || !changed || app.state === 'deploying'} />
    </form>
  )
}

export function Settings({ app, details, refresh }: Props) {
  return (
    <div className="settings">
      {details.source && <Code app={app} source={details.source} refresh={refresh} />}
      {!details.source && app.kind === 'app' && <Image app={app} />}
      <Resources app={app} details={details} refresh={refresh} />
      {app.kind === 'app' && <Folders app={app} details={details} refresh={refresh} />}
      <Removal app={app} />
    </div>
  )
}

function Image({ app }: { app: AppStatus }) {
  const { busy, error, run } = useAction()
  const [image, setImage] = useState(app.image)
  const deploy = (event: FormEvent) => {
    event.preventDefault()
    run(() => api.deploy(app.name, image))
  }
  return (
    <form className="card" onSubmit={deploy}>
      <h2>Image</h2>
      <Field
        label="Docker image"
        hint={
          app.folders.length > 0
            ? 'If the new version does not start, the current one comes back.'
            : 'The current version keeps running until the new one is ready.'
        }
        value={image}
        onChange={(event) => setImage(event.target.value)}
        required
        {...verbatim}
      />
      <ErrorText text={error} />
      <button className="pill dark" disabled={busy || app.state === 'deploying'}>
        Deploy this image
      </button>
    </form>
  )
}

interface CodeProps {
  app: AppStatus
  source: Source
  refresh: () => void
}

function Code({ app, source, refresh }: CodeProps) {
  const { busy, error, run } = useAction()
  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const text = (name: string) => String(form.get(name)).trim()
    const deploy = (event.nativeEvent as SubmitEvent).submitter?.id === 'deploy'
    const saved = await run(async () => {
      await api.setSource(app.name, {
        repo: source.repo,
        installation_id: source.installation_id,
        branch: text('branch'),
        root_dir: text('directory'),
        dockerfile: text('dockerfile') || null,
        auto_deploy: form.has('auto'),
      })
      if (deploy) await api.deploy(app.name)
    })
    if (saved) refresh()
  }
  return (
    <form className="card" onSubmit={save}>
      <div className="card-head">
        <h2>Code</h2>
        <a
          className="link"
          href={`https://github.com/${source.repo}`}
          target="_blank"
          rel="noreferrer"
        >
          {source.repo}
        </a>
      </div>
      <div className="fields">
        <Field label="Branch" name="branch" defaultValue={source.branch} required {...verbatim} />
        <Field
          label="Directory"
          hint="Where the app is, if it is not the whole repository."
          name="directory"
          defaultValue={source.root_dir}
          placeholder="apps/web"
          {...verbatim}
        />
        <Field
          label="Dockerfile"
          hint="Without one, Railpack finds out how to build the app."
          name="dockerfile"
          defaultValue={source.dockerfile ?? ''}
          placeholder="Dockerfile"
          {...verbatim}
        />
        <label className="check">
          <input type="checkbox" name="auto" defaultChecked={source.auto_deploy} />
          {source.installation_id === null
            ? 'Deploy on every push, once GitHub is connected'
            : 'Deploy on every push'}
        </label>
      </div>
      <ErrorText text={error} />
      <div className="row">
        <button id="deploy" className="pill dark" disabled={busy || app.state === 'deploying'}>
          Save and deploy
        </button>
        <button className="pill" disabled={busy}>
          Only save
        </button>
      </div>
    </form>
  )
}

function Resources({ app, details, refresh }: Props) {
  const { busy, error, run } = useAction()
  const { settings, port } = details
  const isApp = app.kind === 'app'
  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const text = (name: string) => String(form.get(name)).trim()
    const cpu = text('cpu')
    const saved = await run(() =>
      api.configure(app.name, {
        memory_mb: Number(text('memory')),
        cpu_millis: cpu ? Math.round(Number(cpu) * 1000) : null,
        port: isApp ? Number(text('port')) || null : settings.port,
        health_path: isApp ? text('health') || null : settings.health_path,
      }),
    )
    if (saved) refresh()
  }
  return (
    <form className="card" onSubmit={save}>
      <h2>{isApp ? 'Limits and health' : 'Limits'}</h2>
      <div className="fields">
        <Field
          label="Memory, in MB"
          hint="If it needs more, it is restarted."
          name="memory"
          type="number"
          inputMode="numeric"
          min={64}
          step={1}
          defaultValue={settings.memory_mb}
          required
        />
        <Field
          label="CPU cores"
          hint="Half a core is 0.5."
          name="cpu"
          type="number"
          inputMode="decimal"
          min={0.1}
          step={0.1}
          defaultValue={settings.cpu_millis === null ? '' : settings.cpu_millis / 1000}
          placeholder="No limit"
        />
        {isApp && (
          <>
            <Field
              label="Port"
              hint="Where the app listens. It also gets this as PORT."
              name="port"
              type="number"
              inputMode="numeric"
              min={1}
              max={65535}
              defaultValue={settings.port ?? ''}
              placeholder={port === null ? 'Not known' : `${port}, found automatically`}
            />
            <Field
              label="Health check path"
              hint="A new version only goes live after this answers."
              name="health"
              defaultValue={settings.health_path ?? ''}
              placeholder="/health"
              pattern="/.*"
              title="Start with a slash, like /health"
              {...verbatim}
            />
          </>
        )}
      </div>
      <ErrorText text={error} />
      <SaveRow app={app} disabled={busy || app.state === 'deploying'} />
    </form>
  )
}

function Removal({ app }: { app: AppStatus }) {
  const [, navigate] = useLocation()
  const { busy, error, run } = useAction()
  const [confirming, setConfirming] = useState(false)
  const [typed, setTyped] = useState('')
  const hasData = app.folders.length > 0
  const remove = async () => {
    if (await run(() => api.remove(app.name))) navigate('/')
  }
  return (
    <section className="card">
      <h2>Delete {app.name}</h2>
      <p>
        {hasData
          ? 'This stops it and deletes all of its data and logs. It cannot be undone. Backups stay in your storage.'
          : 'This stops the app and removes it, together with its logs, domains, and variables. It cannot be undone.'}
      </p>
      {confirming && hasData && (
        <Field
          label={`Type ${app.name} to confirm`}
          value={typed}
          onChange={(event) => setTyped(event.target.value)}
          autoFocus
          {...verbatim}
        />
      )}
      <ErrorText text={error} />
      <div className="row">
        {confirming ? (
          <>
            <button
              className="pill danger"
              onClick={remove}
              disabled={busy || (hasData && typed.trim() !== app.name)}
            >
              Yes, delete {app.name}
            </button>
            <button className="pill" onClick={() => setConfirming(false)} autoFocus={!hasData}>
              Keep it
            </button>
          </>
        ) : (
          <button
            className="pill"
            onClick={() => setConfirming(true)}
            disabled={app.state === 'deploying'}
          >
            {app.kind === 'app' ? 'Delete app' : 'Delete database'}
          </button>
        )}
      </div>
    </section>
  )
}

function SaveRow({ app, disabled }: { app: AppStatus; disabled: boolean }) {
  return (
    <div className="save">
      <button className="pill dark" disabled={disabled}>
        Save
      </button>
      <small>{applied(app)}</small>
    </div>
  )
}
