import { CheckIcon, ClockIcon, WarningIcon, XIcon } from '@phosphor-icons/react'
import { type ReactNode, useCallback, useEffect, useState } from 'react'
import { type Return, api } from './api'
import { Confirm, ErrorText } from './form'
import { useAction } from './hooks'
import { moment } from './time'

const MARKS: Record<Return['status'], ReactNode> = {
  waiting: <ClockIcon weight="bold" />,
  active: <ClockIcon weight="bold" />,
  succeeded: <CheckIcon weight="bold" />,
  failed: <WarningIcon weight="bold" />,
}

const isOnItsWay = ({ status }: Return) => status === 'waiting' || status === 'active'

/** The apps that come from another server, until someone says that they saw it. */
export function useReturns() {
  const [returns, setReturns] = useState<Return[]>([])
  const load = useCallback(
    () =>
      api.returns().then(setReturns, () => {
        // It asks again, and the last answer is better than none.
      }),
    [],
  )
  useEffect(() => {
    load()
  }, [load])
  const isMoving = returns.some(isOnItsWay)
  useEffect(() => {
    if (!isMoving) return
    const timer = setInterval(load, 3000)
    return () => clearInterval(timer)
  }, [isMoving, load])
  return { returns, isMoving, load }
}

export function Returns({ returns, isMoving, load }: ReturnType<typeof useReturns>) {
  const { busy, error, run } = useAction()
  if (returns.length === 0) return null

  const here = returns.filter(({ status }) => status === 'succeeded').length
  const act = (action: () => Promise<void>) =>
    run(async () => {
      await action()
      await load()
    })
  return (
    <section className="sheet settings below" aria-labelledby="returns">
      <div className="card">
        <div className="card-head">
          <h2 id="returns">Back from your backup</h2>
          {!isMoving && (
            <button className="pill" disabled={busy} onClick={() => act(api.dismissReturns)}>
              <XIcon weight="bold" />
              Close
            </button>
          )}
        </div>
        <p role="status">
          {here} of {returns.length} {returns.length === 1 ? 'app is' : 'apps are'} back.
          {isMoving && ' They come one at a time, databases first.'}
        </p>
        <p>
          Point the DNS of your domains to this server, and keep the old server off. Two servers with
          the same apps would both write backups to the same place.
        </p>
        <ErrorText text={error} />
      </div>
      <ul className="list">
        {returns.map((app) => (
          <li key={app.name} className="deploy">
            <span
              className={`mark ${app.status === 'waiting' ? 'canceled' : app.status}`}
              aria-hidden="true"
            >
              {MARKS[app.status]}
            </span>
            <div>
              <strong>{app.name}</strong>
              <small>{about(app)}</small>
            </div>
            {app.status === 'failed' && (
              <div className="row">
                <button
                  className="pill"
                  aria-label={`Try again with ${app.name}`}
                  disabled={busy}
                  onClick={() => act(() => api.retryReturn(app.name, false))}
                >
                  Try again
                </button>
                {app.has_data && app.backup_at === null && (
                  <Confirm
                    label="Start it empty"
                    question={`Start ${app.name} without its data? Its folders begin with nothing in them.`}
                    yes="Yes, start it empty"
                    disabled={busy}
                    onConfirm={() => act(() => api.retryReturn(app.name, true))}
                  />
                )}
              </div>
            )}
          </li>
        ))}
      </ul>
    </section>
  )
}

function about({ status, has_data, backup_at, error }: Return): string {
  if (status === 'failed') return error ?? 'It did not come back.'
  const from = backup_at === null ? 'no data' : `the data of ${moment(backup_at)}`
  if (status === 'waiting') return 'Waiting for its turn'
  if (status === 'active') return has_data ? `Coming back with ${from}` : 'Coming back'
  return has_data ? `Back with ${from}` : 'Back'
}
