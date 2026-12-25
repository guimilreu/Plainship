import { GithubLogoIcon } from '@phosphor-icons/react'
import { type FormEvent, useCallback, useEffect, useState } from 'react'
import { Link } from 'wouter'
import {
  type Alerts as AlertSettings,
  type Destination,
  type GitHubApp,
  type PanelInfo,
  type Retention,
  api,
} from '../api'
import { Access, AssistantSettings } from '../assistant/settings'
import { toDomain } from '../domain'
import { Confirm, ErrorText, Field, verbatim } from '../form'
import { useAction, useTitle } from '../hooks'
import { bytes } from '../usage'
import { TwoFactor } from './two-factor'

export function Server() {
  const [info, setInfo] = useState<PanelInfo | null>(null)
  const { busy, error, run } = useAction()
  const [done, setDone] = useState<string | null>(null)
  useTitle('Settings')

  const refresh = useCallback(() => run(async () => setInfo(await api.panel())), [run])
  useEffect(() => {
    refresh()
  }, [refresh])

  const waiting = info?.domain?.ready === false
  useEffect(() => {
    if (!waiting) return
    const timer = setInterval(() => api.panel().then(setInfo, () => {}), 3000)
    return () => clearInterval(timer)
  }, [waiting])

  const domain = info?.domain
  const setDomain = (name: string | null) => {
    setDone(null)
    run(async () => {
      await api.setPanelDomain(name)
      setDone(name ? 'Saved.' : 'The panel is only reachable from the server now.')
      setInfo(await api.panel())
    })
  }
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    setDomain(toDomain(String(new FormData(event.currentTarget).get('domain'))))
  }

  return (
    <div className="sheet settings solo">
      <h1>Settings</h1>
      <form className="card" onSubmit={save}>
        <h2>Address of this panel</h2>
        <Field
          label="Domain"
          hint="Opens the panel on the internet, over HTTPS and behind your password. Without one, it is only reachable from the server."
          name="domain"
          key={domain?.name}
          defaultValue={domain?.name}
          placeholder="panel.example.com"
          required
          {...verbatim}
        />
        {domain && (
          <p role="status">
            {domain.ready ? (
              <a className="link" href={`https://${domain.name}`}>
                Open https://{domain.name}
              </a>
            ) : (
              `Waiting for its certificate. Point the DNS of ${domain.name} to this server.`
            )}
          </p>
        )}
        <ErrorText text={error} />
        <div className="save">
          <button className="pill dark" disabled={busy || !info}>
            Save
          </button>
          {domain && (
            <Confirm
              label="Stop using it"
              question={`Close ${domain.name}? The panel is then only reachable from the server, and pushes on GitHub do not deploy anymore.`}
              yes="Yes, close it"
              disabled={busy}
              onConfirm={() => setDomain(null)}
            />
          )}
          <small role="status">{done}</small>
        </div>
      </form>
      <AssistantSettings />
      <Access />
      <Code reachable={info ? domain?.ready === true : null} />
      <Backups />
      <Alerts />
      <Logs />
      <Password />
      <TwoFactor />
      <section className="card">
        <h2>Activity</h2>
        <p>What was done here in the last 90 days, by whom, and from where.</p>
        <Link href="/settings/activity" className="pill">
          See the activity
        </Link>
      </section>
      {info && <p className="fine">Plainship {info.version}</p>}
    </div>
  )
}

/** Takes the place of a card whose settings did not arrive. */
function Missing({ title, error, retry }: { title: string; error: string | null; retry: () => void }) {
  return (
    error && (
      <section className="card">
        <h2>{title}</h2>
        <ErrorText text={error} />
        <button className="pill" onClick={retry}>
          Try again
        </button>
      </section>
    )
  )
}

/** `reachable` is null until it is known. */
function Code({ reachable }: { reachable: boolean | null }) {
  const [app, setApp] = useState<GitHubApp | null>()
  const { busy, error, run } = useAction()
  useEffect(() => {
    run(async () => setApp((await api.github()) ?? null))
  }, [run])

  const connect = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const organization = String(new FormData(event.currentTarget).get('organization')).trim()
    run(async () => {
      const { manifest, state } = await api.githubManifest()
      const owner = organization ? `organizations/${encodeURIComponent(organization)}/` : ''
      // GitHub only takes this from a form that the browser submits.
      const form = document.createElement('form')
      form.method = 'post'
      form.action = `https://github.com/${owner}settings/apps/new?state=${state}`
      const input = document.createElement('input')
      input.type = 'hidden'
      input.name = 'manifest'
      input.value = manifest
      form.append(input)
      document.body.append(form)
      form.submit()
    })
  }
  const disconnect = () =>
    run(async () => {
      await api.disconnectGitHub()
      setApp(null)
    })

  if (app) {
    return (
      <section className="card">
        <h2>GitHub</h2>
        <p>
          Connected as {app.name}. A push deploys the apps that use its branch, and only the
          repositories you chose can be read.
        </p>
        <ErrorText text={error} />
        <div className="row">
          <a className="pill dark" href={`${app.url}/installations/new`}>
            Choose repositories
          </a>
          <Confirm
            label="Disconnect"
            question="Disconnect GitHub? Pushes stop deploying, and apps from private repositories cannot be deployed until you connect it again."
            yes="Yes, disconnect it"
            disabled={busy}
            onConfirm={disconnect}
          />
        </div>
      </section>
    )
  }
  return (
    <form className="card" onSubmit={connect}>
      <h2>GitHub</h2>
      <p>
        Deploy private repositories, and deploy again on every push. Plainship creates a GitHub App
        that belongs to you, so nobody else gets access to your code.
      </p>
      <Field
        label="Organization"
        hint="Leave it empty for the repositories of your own account."
        name="organization"
        placeholder="acme"
        {...verbatim}
      />
      <ErrorText text={error} />
      <div className="save">
        <button className="pill dark" disabled={busy || !reachable || app === undefined}>
          <GithubLogoIcon weight="fill" />
          Connect GitHub
        </button>
        {reachable === false && (
          <small>
            The panel needs a working domain first, because that is where GitHub sends pushes.
          </small>
        )}
      </div>
    </form>
  )
}

function Backups() {
  const [saved, setSaved] = useState<Destination | null>()
  const [done, setDone] = useState<string | null>(null)
  const { busy, error, run } = useAction()
  const load = useCallback(async () => setSaved((await api.destination()) ?? null), [])
  useEffect(() => {
    run(load)
  }, [run, load])

  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const secret = event.currentTarget.elements.namedItem('secret_key') as HTMLInputElement
    const form = new FormData(event.currentTarget)
    const text = (name: string) => String(form.get(name)).trim()
    setDone(null)
    run(async () => {
      await api.setDestination({
        endpoint: text('endpoint'),
        region: text('region'),
        bucket: text('bucket'),
        folder: text('folder'),
        access_key: text('access_key'),
        secret_key: text('secret_key') || null,
      })
      secret.value = ''
      await load()
      setDone('Saved. Plainship wrote a file there, read it, and deleted it.')
    })
  }
  const forget = () =>
    run(async () => {
      await api.forgetDestination()
      await load()
      setDone('Scheduled backups are off. The ones you have stay in the storage.')
    })

  if (saved === undefined) {
    return <Missing title="Backups" error={error} retry={() => run(load)} />
  }
  return (
    <form className="card" onSubmit={save} key={saved ? 'saved' : 'new'}>
      <h2>Backups</h2>
      <p>
        Databases and folders are backed up every night to a storage outside of this server. Any
        S3-compatible one works, like Cloudflare R2, Backblaze B2, or Amazon S3.
      </p>
      <div className="fields">
        <Field
          label="Endpoint"
          name="endpoint"
          type="url"
          defaultValue={saved?.endpoint}
          placeholder="https://s3.eu-west-1.amazonaws.com"
          required
          {...verbatim}
        />
        <Field
          label="Region"
          hint="Some storages have none."
          name="region"
          defaultValue={saved?.region}
          placeholder="eu-west-1"
          {...verbatim}
        />
        <Field label="Bucket" name="bucket" defaultValue={saved?.bucket} required {...verbatim} />
        <Field
          label="Folder"
          hint="For a bucket that has other things too."
          name="folder"
          defaultValue={saved?.folder}
          placeholder="plainship"
          {...verbatim}
        />
        <Field
          label="Access key"
          name="access_key"
          defaultValue={saved?.access_key}
          required
          {...verbatim}
        />
        <Field
          label="Secret key"
          name="secret_key"
          type="password"
          placeholder={saved ? 'Saved' : ''}
          required={!saved}
          autoComplete="new-password"
        />
      </div>
      <ErrorText text={error} />
      <div className="save">
        <button className="pill dark" disabled={busy}>
          {busy ? 'Trying it' : 'Save'}
        </button>
        {saved && (
          <Confirm
            label="Stop using it"
            question="Stop using this storage? Nothing is backed up anymore. The backups you have stay there."
            yes="Yes, stop using it"
            disabled={busy}
            onConfirm={forget}
          />
        )}
        <small role="status">{done}</small>
      </div>
    </form>
  )
}

const RULES = {
  crashes: 'An app crashes',
  deploys: 'A deploy fails',
  usage: 'Memory, CPU, or disk is running out',
  backups: 'A backup fails, or does not work in a test',
  tasks: 'A scheduled task fails',
}

function Alerts() {
  const [saved, setSaved] = useState<AlertSettings | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [done, setDone] = useState<string | null>(null)
  const [refusal, setRefusal] = useState<string | null>(null)
  /** Fields with secrets start again after each time, without them. */
  const [saves, setSaves] = useState(0)
  const { busy, error, run } = useAction()

  const load = useCallback(async () => {
    const { failure, ...settings } = await api.alerts()
    setSaved(settings)
    setFailure(failure)
  }, [])
  useEffect(() => {
    run(load)
  }, [run, load])

  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const text = (name: string) => String(form.get(name) ?? '').trim()
    const number = (name: string) => Number(form.get(name))
    const to = text('to')
    const user = text('user')
    setDone(null)
    if (!to && text('host')) {
      setRefusal('Write who gets the emails, or clear the server that sends them.')
      return
    }
    setRefusal(null)
    const settings: AlertSettings = {
      email: to
        ? {
            to,
            from: text('from') || (user.includes('@') ? user : to.split(',')[0]!),
            host: text('host'),
            port: number('port'),
            user,
            password: String(form.get('password')) || null,
          }
        : null,
      webhook: text('webhook') || null,
      rules: {
        crashes: form.has('crashes'),
        deploys: form.has('deploys'),
        usage: form.has('usage'),
        backups: form.has('backups'),
        tasks: form.has('tasks'),
      },
      thresholds: { cpu: number('cpu'), memory: number('memory'), disk: number('disk') },
    }
    const test = (event.nativeEvent as SubmitEvent).submitter?.getAttribute('value') === 'test'
    run(async () => {
      await api.setAlerts(settings)
      await load()
      setSaves((saves) => saves + 1)
      setFailure(null)
      if (test) await api.testAlerts()
      setDone(test ? 'Saved, and a test is on its way.' : 'Saved.')
    })
  }

  if (!saved) return <Missing title="Alerts" error={error} retry={() => run(load)} />
  const { email, webhook, rules, thresholds } = saved
  return (
    <form className="card" onSubmit={save}>
      <h2>Alerts</h2>
      <p>Hear about a problem once when it starts, and once when it is over.</p>
      <fieldset className="checks">
        <legend>Tell me when</legend>
        {Object.entries(RULES).map(([name, label]) => (
          <label key={name} className="check">
            <input
              type="checkbox"
              name={name}
              defaultChecked={rules[name as keyof typeof RULES]}
            />
            {label}
          </label>
        ))}
      </fieldset>
      <div className="fields thirds">
        <Percent label="Memory above" name="memory" value={thresholds.memory} />
        <Percent label="CPU above" name="cpu" value={thresholds.cpu} />
        <Percent label="Disk above" name="disk" value={thresholds.disk} />
      </div>
      <div className="fields">
        <Field
          label="Email to"
          hint="Separate more than one with commas."
          name="to"
          defaultValue={email?.to}
          placeholder="you@example.com"
          {...verbatim}
        />
        <Field
          key={saves}
          label="Webhook"
          hint={
            webhook
              ? 'The rest is hidden, because whoever has it can write there. Leave it like this to keep it.'
              : 'Slack, Discord, or any address that takes JSON.'
          }
          name="webhook"
          defaultValue={webhook ?? ''}
          placeholder="https://hooks.slack.com/services/…"
          {...verbatim}
        />
      </div>
      <details open={email !== null}>
        <summary>Server that sends the email</summary>
        <div className="fields">
          <Field
            label="Server"
            name="host"
            defaultValue={email?.host}
            placeholder="smtp.example.com"
            {...verbatim}
          />
          <Field
            label="Port"
            name="port"
            type="number"
            min={1}
            max={65535}
            defaultValue={email?.port ?? 587}
          />
          <Field label="User" name="user" defaultValue={email?.user} {...verbatim} />
          <Field
            key={saves}
            label="Password"
            name="password"
            type="password"
            placeholder={email?.user ? 'Saved' : ''}
            autoComplete="new-password"
          />
          <Field
            label="From"
            hint="The user, when it is empty."
            name="from"
            defaultValue={email?.from}
            placeholder="Plainship <panel@example.com>"
            {...verbatim}
          />
        </div>
      </details>
      <ErrorText text={error ?? refusal ?? (failure && `The last alert did not arrive. ${failure}`)} />
      <div className="save">
        <button className="pill dark" disabled={busy}>
          Save
        </button>
        <button className="pill" value="test" disabled={busy}>
          Save and send a test
        </button>
        <small role="status">{done}</small>
      </div>
    </form>
  )
}

function Percent({ label, name, value }: { label: string; name: string; value: number }) {
  return (
    <Field
      label={`${label} (%)`}
      name={name}
      type="number"
      min={10}
      max={100}
      defaultValue={value}
      required
    />
  )
}

function Password() {
  const [done, setDone] = useState(false)
  const { busy, error, run } = useAction()
  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = event.currentTarget
    const { current, password } = Object.fromEntries(new FormData(form)) as Record<string, string>
    setDone(false)
    if (await run(() => api.changePassword(current!, password!))) {
      form.reset()
      setDone(true)
    }
  }
  return (
    <form className="card" onSubmit={save}>
      <h2>Password</h2>
      <p>Changing it signs you out everywhere else.</p>
      <div className="fields">
        <Field
          label="Current password"
          name="current"
          type="password"
          autoComplete="current-password"
          required
        />
        <Field
          label="New password"
          name="password"
          type="password"
          autoComplete="new-password"
          minLength={12}
          required
        />
      </div>
      <ErrorText text={error} />
      <div className="save">
        <button className="pill dark" disabled={busy}>
          Change password
        </button>
        <small role="status">{done && 'Your password is changed.'}</small>
      </div>
    </form>
  )
}

function Logs() {
  const [kept, setKept] = useState<(Retention & { size: number }) | null>(null)
  const [done, setDone] = useState(false)
  const { busy, error, run } = useAction()
  const load = useCallback(async () => setKept(await api.retention()), [])
  useEffect(() => {
    run(load)
  }, [run, load])

  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const [days, megabytes] = [Number(form.get('days')), Number(form.get('megabytes'))]
    setDone(false)
    run(async () => {
      await api.setRetention({ days, megabytes })
      await load()
      setDone(true)
    })
  }

  if (!kept) return <Missing title="Logs" error={error} retry={() => run(load)} />
  return (
    <form className="card" onSubmit={save}>
      <h2>Logs</h2>
      <p>
        They use {bytes(kept.size)} now. The oldest lines go first, starting with the app that writes
        the most.
      </p>
      <div className="fields">
        <Field
          label="Days to keep"
          name="days"
          type="number"
          min={1}
          max={365}
          defaultValue={kept.days}
          required
        />
        <Field
          label="Space to use (MB)"
          name="megabytes"
          type="number"
          min={50}
          max={100000}
          defaultValue={kept.megabytes}
          required
        />
      </div>
      <ErrorText text={error} />
      <div className="save">
        <button className="pill dark" disabled={busy}>
          Save
        </button>
        <small role="status">{done && 'Saved.'}</small>
      </div>
    </form>
  )
}
