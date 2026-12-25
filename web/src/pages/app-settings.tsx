import { ArrowSquareOutIcon, PlusIcon, TrashIcon } from '@phosphor-icons/react'
import { type ChangeEvent, type ClipboardEvent, type FormEvent, useEffect, useState } from 'react'
import { useLocation } from 'wouter'
import { type AppDetails, type AppStatus, type Domain, type Source, type Variable, api } from '../api'
import { DATABASES } from '../databases'
import { counterpart, toDomain } from '../domain'
import { parseEnv } from '../env'
import { Confirm, ErrorText, Field, verbatim } from '../form'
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
  const change = async (action: () => Promise<void>) => {
    await run(action)
    refresh()
  }
  const { domains } = details
  const names = domains.map(({ name }) => name)
  const describe = ({ name, ready, redirect_to }: Domain) => {
    if (!ready) return `Waiting for its certificate. Point the DNS of ${name} to this server.`
    return redirect_to ? `Sends its visitors to ${redirect_to}` : 'Secured with HTTPS'
  }

  return (
    <div className="settings">
      {details.domains.length > 0 && (
        <ul className="list">
          {domains.map((domain) => {
            const { name, ready, redirect_to } = domain
            const other = redirect_to === null ? counterpart(name) : null
            const led = domains.filter((domain) => domain.redirect_to === name)
            return (
              <li key={name} className="domain">
                <div>
                  <strong>{name}</strong>
                  <small>{describe(domain)}</small>
                </div>
                {domains.length > 1 && (
                  <select
                    className="pill"
                    aria-label={`What ${name} does`}
                    value={redirect_to ?? ''}
                    disabled={busy}
                    onChange={({ target }) =>
                      change(() => api.redirectDomain(app.name, name, target.value || null))
                    }
                  >
                    <option value="">Opens {app.name}</option>
                    {names
                      .filter((target) => target !== name)
                      .map((target) => (
                        <option key={target} value={target}>
                          Redirects to {target}
                        </option>
                      ))}
                  </select>
                )}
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
                <Confirm
                  label={<TrashIcon weight="bold" />}
                  className="pill icon"
                  name={`Remove ${name}`}
                  question={
                    led.length > 0
                      ? `Remove ${name}? ${led.map(({ name }) => name).join(', ')} led there, and will open ${app.name} instead.`
                      : `Remove ${name}? It stops opening ${app.name} at once.`
                  }
                  yes="Yes, remove it"
                  disabled={busy}
                  onConfirm={() => change(() => api.removeDomain(app.name, name))}
                />
                {other && !names.includes(other) && (
                  <div className="offer">
                    <small>People may also try {other}. It needs a DNS record too.</small>
                    <button
                      className="pill"
                      disabled={busy}
                      onClick={() => change(() => api.addDomain(app.name, other, name))}
                    >
                      Redirect {other} here
                    </button>
                  </div>
                )}
              </li>
            )
          })}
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

interface Draft {
  /** What the server had when it was started. */
  saved: Variable[]
  variables: Variable[]
}

/** What was typed and not saved, while someone looks at another page. */
const drafts = new Map<string, Draft>()
export const forgetDrafts = () => drafts.clear()

/** Goes on with a draft, and keeps what was added somewhere else since then. */
function resume(draft: Draft | undefined, env: Variable[]): Variable[] {
  if (!draft) return env
  const known = new Set([...draft.saved, ...draft.variables].map(({ key }) => key))
  return [...draft.variables, ...env.filter(({ key }) => !known.has(key))]
}

const EMPTY: Variable = { key: '', value: '' }

export function Environment({ app }: { app: AppStatus }) {
  const [saved, setSaved] = useState<Variable[] | null>(null)
  const [variables, setVariables] = useState<Variable[]>([])
  const [ignored, setIgnored] = useState<string[]>([])
  const [revealed, setRevealed] = useState(false)
  const { busy, error, run } = useAction()

  useEffect(() => {
    run(async () => {
      const env = await api.env(app.name)
      setSaved(env)
      setVariables(resume(drafts.get(app.name), env))
    })
  }, [app.name, run])

  const wanted = variables.filter(({ key, value }) => key || value)
  const changed = saved !== null && JSON.stringify(wanted) !== JSON.stringify(saved)
  useEffect(() => {
    if (changed) drafts.set(app.name, { saved, variables })
    else if (saved) drafts.delete(app.name)
  }, [app.name, changed, saved, variables])

  const rows = variables.length > 0 ? variables : [EMPTY]
  const change = (index: number, part: Partial<Variable>) =>
    setVariables(rows.map((v, i) => (i === index ? { ...v, ...part } : v)))

  const pasteName = (event: ClipboardEvent) => {
    const pasted = parseEnv(event.clipboardData.getData('text'))
    if (pasted.variables.length === 0) return
    event.preventDefault()
    // The last one wins, as in a file.
    const added = new Map(pasted.variables.map(({ key, value }) => [key, value]))
    const kept = wanted.filter(({ key }) => !added.has(key))
    setVariables([...kept, ...Array.from(added, ([key, value]) => ({ key, value }))])
    setIgnored(pasted.ignored)
  }
  // A field with one line would join them.
  const pasteValue = (event: ClipboardEvent, index: number) => {
    const text = event.clipboardData.getData('text').trimEnd()
    if (!text.includes('\n')) return
    event.preventDefault()
    change(index, { value: text })
  }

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
        {rows.map(({ key, value }, index) => {
          const isLong = value.includes('\n')
          const field = {
            className: 'code',
            value,
            placeholder: 'value',
            'aria-label': `Value of ${key || `variable ${index + 1}`}`,
            onPaste: (event: ClipboardEvent) => pasteValue(event, index),
            onChange: (event: ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) =>
              change(index, { value: event.target.value }),
            ...verbatim,
          }
          return (
            <li key={index}>
              <input
                className="code"
                value={key}
                onChange={(event) => change(index, { key: event.target.value })}
                onPaste={pasteName}
                placeholder="NAME"
                aria-label={`Name of variable ${index + 1}`}
                {...verbatim}
              />
              {isLong && revealed ? (
                <textarea rows={Math.min(8, value.split('\n').length)} {...field} />
              ) : (
                <input
                  {...field}
                  type={revealed ? 'text' : 'password'}
                  readOnly={isLong}
                  title={isLong ? 'It has more than one line. Show values to change it.' : undefined}
                />
              )}
              <button
                type="button"
                className="pill icon"
                onClick={() => setVariables(rows.filter((_, i) => i !== index))}
                aria-label={`Remove ${key || `variable ${index + 1}`}`}
                title="Remove"
              >
                <TrashIcon weight="bold" />
              </button>
            </li>
          )
        })}
      </ul>
      {ignored.length > 0 && (
        <p role="status">
          Left out {ignored.join(', ')}, because a name can only have letters, numbers, and
          underscores.
        </p>
      )}
      <div className="row">
        <button type="button" className="pill" onClick={() => setVariables([...rows, EMPTY])}>
          <PlusIcon weight="bold" />
          Add variable
        </button>
        {changed && (
          <button type="button" className="pill" onClick={() => setVariables(saved)}>
            Undo changes
          </button>
        )}
      </div>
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
      <Removal app={app} details={details} />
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
  const [done, setDone] = useState(false)
  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    setDone(false)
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
    if (!saved) return
    setDone(!deploy)
    refresh()
  }
  return (
    <form className="card" onSubmit={save} onChange={() => setDone(false)}>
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
          Deploy on every push
        </label>
      </div>
      {source.installation_id === null && (
        <p>
          Pushes only arrive from repositories that Plainship can read through GitHub, which you
          connect in Settings.
        </p>
      )}
      <ErrorText text={error} />
      <div className="save">
        {/* First, because it is the one that Enter uses. */}
        <button className="pill dark" disabled={busy}>
          Save
        </button>
        <button id="deploy" className="pill" disabled={busy || app.state === 'deploying'}>
          Save and deploy
        </button>
        <small role="status">{done && 'Saved. The next deploy uses it.'}</small>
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
          min={app.kind === 'app' ? 64 : DATABASES[app.kind].leastMemory}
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
          step={0.01}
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

function Removal({ app, details }: { app: AppStatus; details: AppDetails }) {
  const [, navigate] = useLocation()
  const { busy, error, run } = useAction()
  const [confirming, setConfirming] = useState(false)
  const [typed, setTyped] = useState('')
  const { has_data: hasData, has_backups: hasBackups } = details
  const remove = async () => {
    const removed = await run(() => api.remove(app.name))
    if (!removed) return
    drafts.delete(app.name)
    // It takes a while, and someone may be somewhere else by then.
    if (location.pathname.startsWith(`/apps/${app.name}/`)) navigate('/')
  }
  const cancel = () => {
    setConfirming(false)
    setTyped('')
  }
  return (
    <section className="card">
      <h2>Delete {app.name}</h2>
      <p>
        {hasData
          ? 'This stops it and deletes all of its data, logs, domains, and variables. It cannot be undone.'
          : 'This stops the app and removes it, together with its logs, domains, and variables. It cannot be undone.'}
        {hasBackups && ' Its backups stay in your storage.'}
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
            <button className="pill" onClick={cancel} autoFocus={!hasData}>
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
