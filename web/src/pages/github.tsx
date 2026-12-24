import { useEffect, useRef } from 'react'
import { Link, Redirect } from 'wouter'
import { api } from '../api'
import { useAction, useTitle } from '../hooks'
import { Panel } from '../panel'

/** Where GitHub sends people back to, after each of the two steps there. */
export function GitHub() {
  const query = new URLSearchParams(location.search)
  const [code, state] = [query.get('code'), query.get('state')]
  const { error, run } = useAction()
  const asked = useRef(false)
  useTitle('GitHub')

  useEffect(() => {
    // The code works only once.
    if (!code || !state || asked.current) return
    asked.current = true
    run(async () => location.replace((await api.connectGitHub(code, state)).url))
  }, [code, state, run])

  if (!code || !state) return <Redirect to="/new" replace />
  return (
    <Panel pose={error ? 'crashed' : 'warming'}>
      <div role={error ? 'alert' : 'status'}>
        <h1 data-clear>{error ? 'GitHub was not connected' : 'Connecting GitHub'}</h1>
        <p data-clear>{error ?? 'Next, choose which repositories Plainship can read.'}</p>
        {error && (
          <div className="row">
            <Link href="/settings" className="pill hot">
              Back to Settings
            </Link>
          </div>
        )}
      </div>
    </Panel>
  )
}
