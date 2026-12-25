import { CheckIcon, CopyIcon } from '@phosphor-icons/react'
import { useCallback, useEffect, useState } from 'react'
import {
  type DiskReport,
  type PanelBackupStatus,
  type Release,
  type UpgradeStatus,
  api,
} from '../api'
import { Confirm, ErrorText } from '../form'
import { useAction } from '../hooks'
import { moment } from '../time'
import { bytes } from '../usage'
import '../operation.css'

const RELEASES = 'https://github.com/guimilreu/Plainship/releases'

export function PanelBackup() {
  const [status, setStatus] = useState<PanelBackupStatus | null>(null)
  const [code, setCode] = useState<string | null>(null)
  const [done, setDone] = useState<string | null>(null)
  const { busy, error, run } = useAction()
  const load = useCallback(async () => setStatus(await api.panelBackup()), [])
  useEffect(() => {
    run(load)
  }, [run, load])

  const turnOn = () => {
    setDone(null)
    run(async () => {
      setCode((await api.setPanelBackup(true)).code)
      await load()
    })
  }
  const turnOff = () => {
    setDone(null)
    run(async () => {
      await api.setPanelBackup(false)
      await load()
      setDone('It is off. The backups you have stay in the storage.')
    })
  }
  const backUp = () => {
    setDone(null)
    run(async () => {
      try {
        await api.backUpPanel()
        setDone('Backed up. Plainship read it again to be sure.')
      } finally {
        await load()
      }
    })
  }

  return (
    <section className="card" aria-busy={!status && !error}>
      <h2>Backup of the panel</h2>
      <p>
        If this server is lost, a new one can take its place, with every app, domain, variable, and
        setting. Once a day a copy goes to the storage of your backups, encrypted with a code that
        only you have.
      </p>
      {code && <Code code={code} onKept={() => setCode(null)} />}
      {status && !status.ready && <p>Choose a storage under Backups first.</p>}
      {status?.enabled && !code && <p role="status">{lastBackup(status)}</p>}
      <ErrorText
        text={error ?? (status?.last?.error ? `The last one failed. ${status.last.error}` : null)}
      />
      {!code && (
        <div className="save">
          {!status && error && (
            <button className="pill" onClick={() => run(load)}>
              Try again
            </button>
          )}
          {status && !status.enabled && (
            <button className="pill dark" disabled={busy || !status.ready} onClick={turnOn}>
              Turn on
            </button>
          )}
          {status?.enabled && (
            <>
              <button className="pill dark" disabled={busy || !status.ready} onClick={backUp}>
                {busy ? 'Working' : 'Back up the panel now'}
              </button>
              <Confirm
                label="Make a new code"
                question="Make a new recovery code? The next backups open with the new one. The ones you have still need the old code."
                yes="Yes, make a new one"
                disabled={busy || !status.ready}
                onConfirm={turnOn}
              />
              <Confirm
                label="Turn off"
                question="Turn off the backup of the panel? If this server is lost, its apps and settings have to be made again by hand."
                yes="Yes, turn it off"
                disabled={busy}
                onConfirm={turnOff}
              />
            </>
          )}
          <small role="status">{done}</small>
        </div>
      )}
    </section>
  )
}

function lastBackup({ last }: PanelBackupStatus): string {
  if (!last?.good_at) return 'The first one is made in a moment.'
  const size = last.size === null ? '' : `, ${bytes(last.size)}`
  return `Last good backup: ${moment(last.good_at)}${size}.`
}

function Code({ code, onKept }: { code: string; onKept: () => void }) {
  const [copied, setCopied] = useState(false)
  const copy = () =>
    // Without HTTPS the browser refuses, and a person selects it.
    navigator.clipboard?.writeText(code).then(
      () => setCopied(true),
      () => {},
    )
  return (
    <div className="hint" role="group" aria-label="Your recovery code">
      <strong>Keep this recovery code</strong>
      <p>
        Put it in your password manager, or on paper. It is shown only now, and without it nobody can
        open the backups, not even you.
      </p>
      <div className="secret">
        <output className="code recovery" aria-label="Recovery code">
          {code}
        </output>
        <button className="pill" onClick={copy}>
          {copied ? <CheckIcon weight="bold" /> : <CopyIcon weight="bold" />}
          {copied ? 'Copied' : 'Copy'}
        </button>
        <button className="pill dark" onClick={onKept}>
          I kept it
        </button>
      </div>
    </div>
  )
}

const HOUR = 3600

export function Upgrade() {
  const [status, setStatus] = useState<UpgradeStatus | null>(null)
  const [waiting, setWaiting] = useState(false)
  const { busy, error, run } = useAction()
  const load = useCallback(async () => {
    const status = await api.upgrades()
    setStatus(status)
    if (status.report) setWaiting(status.report.state === 'active')
  }, [])
  useEffect(() => {
    run(load)
  }, [run, load])

  const version = status?.version
  useEffect(() => {
    if (!waiting) return
    // The panel is away for a part of this, so failures say nothing.
    const timer = setInterval(async () => {
      try {
        // An older version may know nothing about upgrades.
        if ((await api.panel()).version !== version) return location.reload()
        await load()
      } catch {}
    }, 2000)
    return () => clearInterval(timer)
  }, [waiting, version, load])

  const ask = (wish: { version: string } | { revert: true }) =>
    run(async () => {
      await api.upgrade(wish)
      setWaiting(true)
    })
  const setCheck = (check: boolean) =>
    run(async () => {
      await api.setUpgradeCheck(check)
      await load()
    })

  if (!status) {
    return (
      <section className="card" aria-busy={!error}>
        <h2>Version</h2>
        <ErrorText text={error} />
        {error && (
          <button className="pill" onClick={() => run(load)}>
            Try again
          </button>
        )}
      </section>
    )
  }
  const { managed, check, releases, previous, report } = status
  const [newest] = releases
  const isRecent = report && Date.now() / 1000 - report.at < 24 * HOUR
  const failure = !waiting && isRecent && report.state === 'failed' ? report.error : null
  return (
    <section className="card" aria-busy={waiting}>
      <h2>Version</h2>
      {waiting ? (
        <p role="status">
          Installing another version. The panel stops for a moment, and this page comes back by
          itself. Your apps keep running.
        </p>
      ) : (
        <p role="status">
          {isRecent && report.state === 'succeeded'
            ? `Plainship ${status.version} is installed${report.reverts ? ', the version from before' : ''}.`
            : `This is Plainship ${status.version}.`}{' '}
          {newest ? `Plainship ${newest.version} is out.` : lastLook(status)}
        </p>
      )}
      {!waiting && releases.map((release) => <Changes key={release.version} release={release} />)}
      <ErrorText
        text={
          error ??
          (failure && `The last change of version did not work. ${failure}`) ??
          (check && status.error ? `Could not look for new versions. ${status.error}` : null)
        }
      />
      {newest && !managed && (
        <p>
          This panel does not run as a service, so it cannot replace itself. Stop it, install{' '}
          <a className="link" href={`${RELEASES}/tag/v${newest.version}`}>
            the new version
          </a>
          , and start it again. On a server with the service, <code>sudo plainship upgrade</code>{' '}
          does the same as this card.
        </p>
      )}
      {managed && !waiting && (newest || previous) && (
        <div className="save">
          {newest && (
            <button
              className="pill dark"
              disabled={busy}
              onClick={() => ask({ version: newest.version })}
            >
              Install {newest.version}
            </button>
          )}
          {previous && (
            <Confirm
              label={`Go back to ${previous}`}
              question={`Go back to Plainship ${previous}? Your apps keep running. When the two versions store things in different ways, what you changed in the panel since the upgrade is lost.`}
              yes="Yes, go back"
              disabled={busy}
              onConfirm={() => ask({ revert: true })}
            />
          )}
        </div>
      )}
      <label className="check">
        <input
          type="checkbox"
          checked={check}
          disabled={busy || waiting}
          onChange={(event) => setCheck(event.target.checked)}
        />
        Look for new versions once a day
      </label>
      <small>It asks GitHub for the list of versions, and says nothing about this server.</small>
    </section>
  )
}

function lastLook({ check, checked_at, error }: UpgradeStatus): string {
  if (!check || error) return ''
  return checked_at === null ? '' : `Nothing newer was out ${moment(checked_at)}.`
}

/** What changed, without the marks of Markdown. */
function Changes({ release }: { release: Release }) {
  const lines = release.notes
    .split('\n')
    .map((line) =>
      line
        .replace(/^\s*(#+|[-*])\s+/, '')
        .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
        .replace(/\*\*|`/g, '')
        .trim(),
    )
    .filter((line) => line && !line.startsWith('Full Changelog'))
  return (
    <details open>
      <summary>What changed in {release.version}</summary>
      <ul className="changes">
        {lines.map((line, n) => (
          <li key={n}>{line}</li>
        ))}
        <li>
          <a
            className="link"
            href={`${RELEASES}/tag/v${release.version}`}
            target="_blank"
            rel="noreferrer"
          >
            {release.version} on GitHub
          </a>
        </li>
      </ul>
    </details>
  )
}

const PARTS: Record<keyof DiskReport['parts'], string> = {
  apps: 'Apps that run',
  old_versions: 'Old versions of apps',
  builds: 'What builds keep to be faster',
  data: 'Databases and folders',
  panel: 'Logs, usage, and the panel',
  other_docker: 'Other things in Docker',
  everything_else: 'Everything else on the server',
}

export function Disk() {
  const [disk, setDisk] = useState<DiskReport | null>(null)
  const [done, setDone] = useState<string | null>(null)
  const [skipped, setSkipped] = useState<string[]>([])
  const [cleaning, setCleaning] = useState(false)
  const { busy, error, run } = useAction()
  const load = useCallback(async () => setDisk(await api.disk()), [])
  useEffect(() => {
    run(load)
  }, [run, load])

  const clean = async () => {
    setDone(null)
    setSkipped([])
    setCleaning(true)
    await run(async () => {
      const { freed, skipped, report } = await api.cleanDisk()
      setDisk(report)
      setSkipped(skipped)
      setDone(freed > 0 ? `${bytes(freed)} are free again.` : 'There was nothing to remove.')
    })
    setCleaning(false)
  }

  const spare = disk ? disk.spare.old_versions + disk.spare.builds : 0
  return (
    <section className="card" aria-busy={busy}>
      <h2>Disk</h2>
      {disk ? (
        <p>
          {bytes(disk.free)} of {bytes(disk.total)} are free.
        </p>
      ) : (
        !error && <p role="status">Looking at what uses it. This can take a moment.</p>
      )}
      {disk && (
        <ul className="uses">
          {Object.entries(PARTS).map(([name, label]) => {
            const size = disk.parts[name as keyof typeof PARTS]
            return (
              <li key={name}>
                <span>{label}</span>
                <b>{bytes(size)}</b>
                <i aria-hidden="true">
                  <i style={{ width: `${(size / disk.total) * 100}%` }} />
                </i>
              </li>
            )
          })}
        </ul>
      )}
      <ErrorText text={error} />
      {skipped.length > 0 && (
        <ul className="changes" aria-label="What stayed">
          {skipped.map((what) => (
            <li key={what}>{what}</li>
          ))}
        </ul>
      )}
      <div className="save">
        {!disk && error && (
          <button className="pill" onClick={() => run(load)}>
            Try again
          </button>
        )}
        {disk && spare > 0 && (
          <Confirm
            label={cleaning ? 'Cleaning' : `Free up ${bytes(spare)}`}
            question={whatGoes(disk.spare)}
            yes="Yes, remove them"
            disabled={busy}
            onConfirm={clean}
          />
        )}
        <small role="status">
          {done ?? (disk && spare === 0 && 'There is nothing that Plainship can remove safely.')}
        </small>
      </div>
    </section>
  )
}

function whatGoes({ old_versions, versions, builds }: DiskReport['spare']): string {
  const olds = `${versions} old ${versions === 1 ? 'version' : 'versions'} of your apps (${bytes(old_versions)})`
  const things = [versions > 0 && olds, builds > 0 && `what builds keep (${bytes(builds)})`]
  const results = [
    versions > 0 && 'Going back to one of those versions downloads or builds it again.',
    builds > 0 && 'The next build of each app takes longer.',
  ]
  return `Remove ${things.filter(Boolean).join(' and ')}? ${results.filter(Boolean).join(' ')} Your data stays, and so does what Plainship did not make.`
}
