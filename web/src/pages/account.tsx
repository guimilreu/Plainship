import { type FormEvent, useEffect, useState } from 'react'
import { api } from '../api'
import { ErrorText, Field } from '../form'
import { useAction, useTitle } from '../hooks'
import { Panel } from '../panel'

/** The token travels after the #, which browsers never send to a server. */
const setupToken = () => new URLSearchParams(location.hash.slice(1)).get('setup')

export function Account({ setup, onDone }: { setup: boolean; onDone: () => void }) {
  const { busy, error, run } = useAction()
  const [token, setToken] = useState(setupToken)
  // Pasting the link in a tab that is already here does not load it again.
  useEffect(() => {
    const update = () => setToken(setupToken())
    addEventListener('hashchange', update)
    return () => removeEventListener('hashchange', update)
  }, [])
  useTitle(setup ? 'Set up' : 'Sign in')

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const email = String(form.get('email'))
    const password = String(form.get('password'))
    const done = await run(() =>
      setup ? api.setUp(token ?? '', email, password) : api.signIn(email, password),
    )
    if (!done) return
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
            Plainship prints it every time it starts, so only someone with access to the server can
            create the account. Look for the line that begins with “Create your account”.
          </p>
        </div>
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
        </form>
      )}
    </main>
  )
}
