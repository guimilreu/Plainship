import { type FormEvent, useEffect, useState } from 'react'
import { api } from '../api'
import { ErrorText, Field, verbatim } from '../form'
import { useAction, useTitle } from '../hooks'
import { Panel } from '../panel'
import { BringBack } from './bring-back'

/** The token travels after the #, which browsers never send to a server. */
const setupToken = () => new URLSearchParams(location.hash.slice(1)).get('setup')

interface Credentials {
  email: string
  password: string
}

export function Account({ setup, onDone }: { setup: boolean; onDone: () => void }) {
  const { busy, error, run } = useAction()
  /** Set once they are right and a code is still missing. Never leaves memory. */
  const [credentials, setCredentials] = useState<Credentials | null>(null)
  const [token, setToken] = useState(setupToken)
  // Pasting the link in a tab that is already here does not load it again.
  useEffect(() => {
    const update = () => setToken(setupToken())
    addEventListener('hashchange', update)
    return () => removeEventListener('hashchange', update)
  }, [])
  const [bringingBack, setBringingBack] = useState(false)
  useTitle(setup ? 'Set up' : 'Sign in')

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const email = String(form.get('email'))
    const password = String(form.get('password'))
    let needsCode = false
    const done = await run(async () => {
      if (setup) return api.setUp(token ?? '', email, password)
      needsCode = (await api.signIn(email, password))?.status === 'needs_code'
    })
    if (!done) return
    if (needsCode) {
      setCredentials({ email, password })
      return
    }
    finish()
  }
  const finish = () => {
    setBringingBack(false)
    history.replaceState(null, '', location.pathname)
    onDone()
  }

  return (
    <main className="entrance">
      <Panel pose="waiting" centered>
        <span />
      </Panel>
      {setup && !token ? (
        <div className="account">
          <h1>Open your setup link</h1>
          <p>
            Only someone with access to the server can create the account. To see the link, run this
            on the server: <code>sudo cat /var/lib/plainship/setup-link</code>
          </p>
        </div>
      ) : credentials ? (
        <CodeForm {...credentials} onDone={finish} onBack={() => setCredentials(null)} />
      ) : setup && token && bringingBack ? (
        <BringBack token={token} onBack={() => setBringingBack(false)} onDone={finish} />
      ) : (
        <form className="account" onSubmit={submit}>
          <h1>{setup ? 'Your server is ready for takeoff' : 'Welcome back'}</h1>
          {setup && <p>Create your account. It is the only one that can open this panel.</p>}
          <Field
            label="Email"
            name="email"
            type="email"
            autoComplete="username"
            required
            autoFocus
          />
          <Field
            label="Password"
            hint={setup ? 'At least 12 characters.' : undefined}
            name="password"
            type="password"
            autoComplete={setup ? 'new-password' : 'current-password'}
            minLength={setup ? 12 : undefined}
            maxLength={256}
            required
          />
          <ErrorText text={error} />
          <button className="pill dark" disabled={busy}>
            {setup ? 'Create account' : 'Sign in'}
          </button>
          {setup && (
            <p>
              Did you lose a server that had Plainship?{' '}
              <button type="button" className="link" onClick={() => setBringingBack(true)}>
                Bring back a server
              </button>
            </p>
          )}
        </form>
      )}
    </main>
  )
}

interface CodeFormProps extends Credentials {
  onDone: () => void
  onBack: () => void
}

function CodeForm({ email, password, onDone, onBack }: CodeFormProps) {
  const { busy, error, run, forget } = useAction()
  /** Whether it is a recovery code, for someone without the phone. */
  const [recovery, setRecovery] = useState(false)
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const code = String(new FormData(event.currentTarget).get('code'))
    if (await run(() => api.signIn(email, password, code))) onDone()
  }
  return (
    <form className="account" onSubmit={submit}>
      <h1>{recovery ? 'Use a recovery code' : 'One more step'}</h1>
      <p>
        {recovery
          ? 'Write one of the codes that you saved when you turned on two-factor sign-in. Each one works once.'
          : 'Open your authenticator app and write the code that it shows for Plainship.'}
      </p>
      <Field
        key={String(recovery)}
        label={recovery ? 'Recovery code' : 'Code'}
        name="code"
        inputMode={recovery ? 'text' : 'numeric'}
        required
        autoFocus
        {...verbatim}
        autoComplete={recovery ? 'off' : 'one-time-code'}
      />
      <ErrorText text={error} />
      <div className="row">
        <button className="pill dark" disabled={busy}>
          Sign in
        </button>
        <button
          type="button"
          className="pill"
          onClick={() => {
            forget()
            setRecovery(!recovery)
          }}
        >
          {recovery ? 'Use the app' : 'Use a recovery code'}
        </button>
        <button type="button" className="pill" onClick={onBack}>
          Back
        </button>
      </div>
    </form>
  )
}
