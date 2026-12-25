import { useCallback, useEffect, useState } from 'react'
import { Redirect, Route, Switch } from 'wouter'
import { ApiError, api, type Session } from './api'
import { AssistantProvider } from './assistant'
import { LiveContext, useLiveSource } from './hooks'
import { Layout } from './layout'
import { Account } from './pages/account'
import { ActivityPage } from './pages/activity'
import { AppPage } from './pages/app-page'
import { Catalog, Install } from './pages/catalog'
import { forgetDrafts } from './pages/app-settings'
import { GitHub } from './pages/github'
import { Home } from './pages/home'
import { NewApp } from './pages/new-app'
import { Server } from './pages/server'
import { TimeMachine } from './time'

/** The ones of this panel, which share the session. */
const OTHER_TABS = new BroadcastChannel('plainship-session')

export function App() {
  const [session, setSession] = useState<Session | null>(null)
  const [error, setError] = useState<string | null>(null)

  const refresh = useCallback(() => {
    setError(null)
    api.session().then(setSession, (err: ApiError) => setError(err.message))
  }, [])

  useEffect(() => {
    refresh()
    const signedOut = () => setSession({ status: 'signed_out' })
    addEventListener('signed-out', signedOut)
    OTHER_TABS.addEventListener('message', signedOut)
    return () => {
      removeEventListener('signed-out', signedOut)
      OTHER_TABS.removeEventListener('message', signedOut)
    }
  }, [refresh])

  // They have secrets of whoever was here.
  const isSignedIn = session?.status === 'signed_in'
  useEffect(() => {
    if (!isSignedIn) forgetDrafts()
  }, [isSignedIn])

  if (error) {
    return (
      <main className="alone">
        <h1>Plainship is not answering</h1>
        <p>{error}</p>
        <button className="pill dark" onClick={refresh}>
          Try again
        </button>
      </main>
    )
  }
  if (!session) return null
  if (session.status !== 'signed_in') {
    return <Account setup={session.status === 'needs_setup'} onDone={refresh} />
  }
  const signedOut = () => {
    setSession({ status: 'signed_out' })
    OTHER_TABS.postMessage('signed-out')
  }
  return <SignedIn onSignedOut={signedOut} />
}

function SignedIn({ onSignedOut }: { onSignedOut: () => void }) {
  const live = useLiveSource()
  return (
    <LiveContext value={live}>
      <TimeMachine>
        <AssistantProvider>
          <Layout onSignedOut={onSignedOut}>
            <Switch>
              <Route path="/" component={Home} />
              <Route path="/new" component={NewApp} />
              <Route path="/catalog" component={Catalog} />
              <Route path="/catalog/:id">{({ id }) => <Install key={id} id={id} />}</Route>
              <Route path="/github" component={GitHub} />
              <Route path="/settings" component={Server} />
              <Route path="/settings/activity" component={ActivityPage} />
              <Route path="/apps/:name/:tab?">
                {({ name, tab }) => <AppPage key={name} name={name} tab={tab} />}
              </Route>
              <Route>
                <Redirect to="/" replace />
              </Route>
            </Switch>
          </Layout>
        </AssistantProvider>
      </TimeMachine>
    </LiveContext>
  )
}
