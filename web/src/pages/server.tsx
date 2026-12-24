import { GithubLogoIcon } from '@phosphor-icons/react'
import { type FormEvent, useCallback, useEffect, useState } from 'react'
import { type GitHubApp, type PanelInfo, api } from '../api'
import { toDomain } from '../domain'
import { ErrorText, Field, verbatim } from '../form'
import { useAction, useTitle } from '../hooks'

export function Server() {
  const [info, setInfo] = useState<PanelInfo | null>(null)
  const { busy, error, run } = useAction()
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

  if (!info) return error ? <p className="empty sheet">{error}</p> : <div aria-busy="true" />
  const { domain, version } = info

  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const text = String(new FormData(event.currentTarget).get('domain')).trim()
    run(async () => {
      await api.setPanelDomain(text ? toDomain(text) : null)
      setInfo(await api.panel())
    })
  }

  return (
    <div className="sheet settings solo">
      <h1>Settings</h1>
      <form className="card" onSubmit={save}>
        <h2>Address of this panel</h2>
        <Field
          label="Domain"
          hint="Opens the panel on the internet, over HTTPS and behind your password. Leave it empty to keep it reachable only from the server."
          name="domain"
          defaultValue={domain?.name ?? ''}
          placeholder="panel.example.com"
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
        <button className="pill dark" disabled={busy}>
          Save
        </button>
      </form>
      <Code reachable={domain?.ready === true} />
      <p className="fine">Plainship {version}</p>
    </div>
  )
}

function Code({ reachable }: { reachable: boolean }) {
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
          <button className="pill" onClick={disconnect} disabled={busy}>
            Disconnect
          </button>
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
        {!reachable && (
          <small>
            The panel needs a working domain first, because that is where GitHub sends pushes.
          </small>
        )}
      </div>
    </form>
  )
}
