import {
  ArrowLeftIcon,
  PlugsConnectedIcon,
  RocketLaunchIcon,
  SparkleIcon,
  UserIcon,
  WarningIcon,
} from '@phosphor-icons/react'
import { type ReactNode, useEffect, useId, useState } from 'react'
import { Link } from 'wouter'
import { type ActivityEntry, type Who, api } from '../api'
import { ErrorText } from '../form'
import { useAction, useLive, useTitle } from '../hooks'
import { moment } from '../time'
import './security.css'

/** How many entries the server sends at a time. */
const PAGE = 50

const ACTORS: Record<Who, { name: string; icon: ReactNode }> = {
  person: { name: 'You', icon: <UserIcon weight="fill" /> },
  assistant: { name: 'The assistant', icon: <SparkleIcon weight="fill" /> },
  mcp: { name: 'An MCP client', icon: <PlugsConnectedIcon weight="fill" /> },
  plainship: { name: 'Plainship, by itself', icon: <RocketLaunchIcon weight="fill" /> },
  visitor: { name: 'Someone who did not get in', icon: <WarningIcon weight="fill" /> },
}

export function ActivityPage() {
  useTitle('Activity')
  return (
    <>
      <Link href="/settings" className="pill back">
        <ArrowLeftIcon weight="bold" />
        Settings
      </Link>
      <div className="sheet solo">
        <h1>Activity</h1>
        <Activity />
      </div>
    </>
  )
}

/** Of one app, or of everything with a way to choose one. */
export function Activity({ app: only }: { app?: string }) {
  const { overview } = useLive()
  const [who, setWho] = useState<Who | ''>('')
  const [chosen, setChosen] = useState('')
  const [entries, setEntries] = useState<ActivityEntry[] | null>(null)
  const [hasOlder, setHasOlder] = useState(false)
  const { busy, error, run } = useAction()
  const app = only ?? chosen

  useEffect(() => {
    let old = false
    run(async () => {
      const page = await api.activity({ who, app })
      if (old) return
      setEntries(page)
      setHasOlder(page.length === PAGE)
    })
    return () => {
      old = true
    }
  }, [who, app, run])

  const showOlder = () =>
    run(async () => {
      const page = await api.activity({ who, app, before: entries?.at(-1)?.id })
      setEntries((entries) => [...(entries ?? []), ...page])
      setHasOlder(page.length === PAGE)
    })

  return (
    <div className="activity">
      <div className="fields">
        <Choice label="Who" value={who} onChange={(who) => setWho(who as Who | '')}>
          <option value="">Everyone</option>
          {Object.entries(ACTORS).map(([who, { name }]) => (
            <option key={who} value={who}>
              {name}
            </option>
          ))}
        </Choice>
        {only === undefined && (
          <Choice label="App" value={chosen} onChange={setChosen}>
            <option value="">Everything</option>
            {overview?.apps.map(({ name }) => (
              <option key={name}>{name}</option>
            ))}
          </Choice>
        )}
      </div>
      <ErrorText text={error} />
      {!entries && !error && <div aria-busy="true" />}
      {entries?.length === 0 && (
        <p className="empty">
          {who || chosen
            ? 'Nothing like that in the last 90 days.'
            : 'Nothing yet. What changes here is written down for 90 days.'}
        </p>
      )}
      {entries && entries.length > 0 && (
        <ol className="list" aria-label="Activity">
          {entries.map((entry) => (
            <Entry key={entry.id} entry={entry} />
          ))}
        </ol>
      )}
      {hasOlder && (
        <button className="pill" disabled={busy} onClick={showOlder}>
          Show older
        </button>
      )}
    </div>
  )
}

function Entry({ entry }: { entry: ActivityEntry }) {
  const { who, address, at, text, worked, times } = entry
  const { name, icon } = ACTORS[who]
  return (
    <li>
      <span className={`mark ${who}`} aria-hidden="true">
        {icon}
      </span>
      <div>
        <strong>{text}</strong>
        <small>
          {!worked && who !== 'visitor' && <b className="failed">It did not work. </b>}
          <b>{name}</b>, {moment(at)}
          {address && `, from ${address}`}
          {who === 'person' && !address && ', on the server itself'}
          {times > 1 && `, ${times} times`}
        </small>
      </div>
    </li>
  )
}

interface ChoiceProps {
  label: string
  value: string
  onChange: (value: string) => void
  children: ReactNode
}

function Choice({ label, value, onChange, children }: ChoiceProps) {
  const id = useId()
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <select id={id} value={value} onChange={(event) => onChange(event.target.value)}>
        {children}
      </select>
    </div>
  )
}
