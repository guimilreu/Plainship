import { type FormEvent, useCallback, useEffect, useState } from 'react'
import { type PanelInfo, api } from '../api'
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
      <p className="fine">Plainship {version}</p>
    </div>
  )
}
