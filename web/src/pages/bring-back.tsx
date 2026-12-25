import { type FormEvent, useState } from 'react'
import { type Destination, type PanelPreview, api } from '../api'
import { ErrorText, Field, verbatim } from '../form'
import { useAction, useTitle } from '../hooks'
import { StorageFields, readStorage } from '../storage'
import { moment } from '../time'
import '../operation.css'

interface Wanted {
  destination: Destination
  code: string
}

interface Props {
  /** The one of the setup link. */
  token: string
  onBack: () => void
  /** The other panel is here, and someone can sign in. */
  onDone: () => void
}

/** Puts a panel that was on another server on this new one. */
export function BringBack({ token, onBack, onDone }: Props) {
  const { busy, error, run } = useAction()
  const [wanted, setWanted] = useState<Wanted | null>(null)
  const [found, setFound] = useState<PanelPreview | null>(null)
  const [starting, setStarting] = useState(false)
  useTitle('Bring back a server')

  const look = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const wanted = { destination: readStorage(form), code: String(form.get('code')) }
    run(async () => {
      setFound(await api.lookForPanel(token, wanted.destination, wanted.code))
      setWanted(wanted)
    })
  }
  const choose = (key: string) =>
    run(async () => {
      if (wanted) setFound(await api.lookForPanel(token, wanted.destination, wanted.code, key))
    })
  const start = () =>
    run(async () => {
      if (!wanted || !found) return
      await api.bringPanelBack(token, wanted.destination, wanted.code, found.key)
      setStarting(true)
      await panelStarted()
      onDone()
    })

  if (starting) {
    return (
      <div className="account" role="status" aria-busy="true">
        <h1>Your panel is coming back</h1>
        <p>It starts again with everything it knew. This takes a few seconds.</p>
      </div>
    )
  }
  return (
    <div className="account">
      <h1>Bring back a server</h1>
      {/* It stays on the page, so that going back keeps what was typed. */}
      <form className="look" onSubmit={look} hidden={found !== null}>
        <p>
          For when the old one is gone, and it made backups of the panel. This asks for the storage
          where they are, and for the recovery code.
        </p>
        <StorageFields />
        <Field
          label="Recovery code"
          hint="The one you kept when you turned on the backup of the panel."
          name="code"
          className="code"
          placeholder="XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX"
          required
          {...verbatim}
        />
        <ErrorText text={error} />
        <div className="row">
          <button className="pill dark" disabled={busy}>
            {busy ? 'Looking' : 'Look for backups'}
          </button>
          <button type="button" className="pill" onClick={onBack}>
            Back
          </button>
        </div>
      </form>
      {found && (
        <>
          <p role="status">
            Found the panel of {found.email ?? 'nobody'}, from {moment(found.at)}, made by Plainship{' '}
            {found.version}.
          </p>
          {found.copies.length > 1 && (
            <div className="field">
              <label htmlFor="copy">Backup</label>
              <select
                id="copy"
                value={found.key}
                disabled={busy}
                onChange={(event) => choose(event.target.value)}
              >
                {found.copies.map(({ key, at }) => (
                  <option key={key} value={key}>
                    {capitalize(moment(Date.parse(at) / 1000))}
                  </option>
                ))}
              </select>
            </div>
          )}
          {found.apps.length > 0 ? (
            <ul className="list" aria-label="What comes back">
              {found.apps.map((app) => (
                <li key={app.name}>
                  <div>
                    <strong>{app.name}</strong>
                    <small>{aboutData(app)}</small>
                  </div>
                </li>
              ))}
            </ul>
          ) : (
            <p>It had no apps.</p>
          )}
          <p>
            Make sure that the old server is off. After this, sign in with the email and the password
            that you used there.
          </p>
          <ErrorText text={error} />
          <div className="row">
            <button className="pill dark" disabled={busy} onClick={start}>
              Bring it back
            </button>
            <button className="pill" disabled={busy} onClick={() => setFound(null)}>
              Back
            </button>
          </div>
        </>
      )}
    </div>
  )
}

const capitalize = (text: string) => text[0]!.toUpperCase() + text.slice(1)

function aboutData({ has_data, backup_at }: PanelPreview['apps'][number]): string {
  if (!has_data) return 'Keeps no data'
  return backup_at === null
    ? 'No good backup of its data was found, so it will not start by itself'
    : `Data from ${moment(backup_at)}`
}

/** Until it starts again, the panel does not answer or still has no account. */
async function panelStarted() {
  for (;;) {
    await new Promise((resolve) => setTimeout(resolve, 1000))
    const session = await api.session().catch(() => null)
    if (session && session.status !== 'needs_setup') return
  }
}
