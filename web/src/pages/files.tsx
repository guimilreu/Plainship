import {
  DownloadSimpleIcon,
  FileIcon,
  FileTextIcon,
  FolderIcon,
  LinkSimpleIcon,
} from '@phosphor-icons/react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { type AppStatus, type FileEntry, api } from '../api'
import { ErrorText } from '../form'
import { useAction } from '../hooks'
import { moment } from '../time'
import { bytes } from '../usage'
import './files.css'

/** What the browser can show without getting slow. */
const MAX_SHOWN = 512 * 1024

interface Shown {
  file: FileEntry
  text: string | null
  truncated: boolean
}

/** A name can try to look like something else. */
const visible = (name: string) => name.replace(/[\p{Cc}\p{Cf}\u2028\u2029]/gu, '�')

/** The folders that an app keeps, to look at and take copies from. */
export function Files({ app }: { app: AppStatus }) {
  const [trail, setTrail] = useState<FileEntry[]>([])
  const [list, setList] = useState<{ entries: FileEntry[]; truncated: boolean } | null>(null)
  const [shown, setShown] = useState<Shown | null>(null)
  const { busy, error, run } = useAction()
  const box = useRef<HTMLDivElement>(null)
  /** The last thing that was asked for, because an answer can come late. */
  const wanted = useRef(0)
  const { name } = app
  const folders = app.folders.join('\n')

  const open = useCallback(
    (trail: FileEntry[]) => {
      const turn = ++wanted.current
      run(async () => {
        const list = await api.files(name, trail.at(-1)?.path ?? null)
        if (turn !== wanted.current) return
        const [only] = list.entries
        if (trail.length === 0 && list.entries.length === 1 && only) {
          const inside = await api.files(name, only.path)
          if (turn !== wanted.current) return
          setTrail([only])
          setList(inside)
          return
        }
        setTrail(trail)
        setList(list)
      })
    },
    [name, run],
  )
  useEffect(() => {
    setShown(null)
    open([])
    return () => {
      wanted.current++
    }
  }, [open, folders])

  const show = (file: FileEntry) => {
    const turn = ++wanted.current
    run(async () => {
      const { text, truncated } = await api.fileText(name, file.path)
      if (turn !== wanted.current) return
      setShown({ file, text, truncated })
      box.current?.scrollIntoView({ block: 'nearest' })
    })
  }

  const steps = [...(app.folders.length > 1 ? [null] : []), ...trail]
  return (
    <div ref={box}>
      <nav aria-label="Folder">
        <ol className="trail">
          {steps.map((step, index) => {
            const label = step ? visible(step.name) : 'All folders'
            const isLast = index === steps.length - 1
            return (
              <li key={step?.path ?? ''}>
                {isLast && !shown ? (
                  <span aria-current="location">{label}</span>
                ) : (
                  <button
                    onClick={() => {
                      setShown(null)
                      open(step ? trail.slice(0, trail.indexOf(step) + 1) : [])
                    }}
                  >
                    {label}
                  </button>
                )}
              </li>
            )
          })}
          {shown && (
            <li>
              <span aria-current="location">{visible(shown.file.name)}</span>
            </li>
          )}
        </ol>
      </nav>
      <ErrorText text={error} />
      {shown ? (
        <Content app={app} shown={shown} onClose={() => setShown(null)} />
      ) : !list ? (
        <div aria-busy={!error} />
      ) : list.entries.length === 0 ? (
        <p className="empty">This folder is empty.</p>
      ) : (
        <>
          <ul className="files" aria-busy={busy}>
            {list.entries.map((entry) => (
              <Row
                key={entry.path}
                app={app}
                entry={entry}
                onOpen={
                  entry.kind === 'folder'
                    ? () => open([...trail, entry])
                    : entry.kind === 'file' && entry.size <= MAX_SHOWN
                      ? () => show(entry)
                      : null
                }
              />
            ))}
          </ul>
          {list.truncated && (
            <p className="fine">
              There are more. These are the first {list.entries.length.toLocaleString('en')} that were
              found.
            </p>
          )}
        </>
      )}
    </div>
  )
}

interface RowProps {
  app: AppStatus
  entry: FileEntry
  /** Null for what cannot be looked into. */
  onOpen: (() => void) | null
}

function Row({ app, entry, onOpen }: RowProps) {
  const name = visible(entry.name)
  const Icon = {
    folder: FolderIcon,
    file: onOpen ? FileTextIcon : FileIcon,
    link: LinkSimpleIcon,
    other: FileIcon,
  }[entry.kind]
  const about = [
    entry.kind === 'file' && bytes(entry.size),
    entry.kind === 'link' && 'Link',
    entry.kind === 'other' && 'Not a file',
    entry.modified_at > 0 && moment(entry.modified_at),
  ]
  const canDownload = entry.kind === 'folder' || entry.kind === 'file'
  return (
    <li>
      <Icon weight={entry.kind === 'folder' ? 'fill' : 'bold'} aria-hidden="true" />
      {onOpen ? (
        <button className="name" onClick={onOpen} title={name}>
          {name}
        </button>
      ) : (
        <span className="name" title={name}>
          {name}
        </span>
      )}
      <small>{about.filter(Boolean).join(', ')}</small>
      {canDownload && <Download app={app} entry={entry} />}
    </li>
  )
}

function Download({ app, entry }: { app: AppStatus; entry: FileEntry }) {
  const about = entry.kind === 'folder' ? ' as a tar.gz' : ''
  const label = `Download ${visible(entry.name)}${about}`
  return (
    <a
      className="pill icon"
      href={api.downloadUrl(app.name, entry.path)}
      download
      aria-label={label}
      title={label}
    >
      <DownloadSimpleIcon weight="bold" />
    </a>
  )
}

interface ContentProps {
  app: AppStatus
  shown: Shown
  onClose: () => void
}

function Content({ app, shown: { file, text, truncated }, onClose }: ContentProps) {
  const name = visible(file.name)
  return (
    <section className="card" aria-label={name}>
      <div className="card-head">
        <div>
          <h2 className="file-name">{name}</h2>
          <small>
            {bytes(file.size)}, {moment(file.modified_at)}
          </small>
        </div>
        <div className="row">
          <a className="pill" href={api.downloadUrl(app.name, file.path)} download>
            <DownloadSimpleIcon weight="bold" />
            Download
          </a>
          <button className="pill" onClick={onClose} autoFocus>
            Close
          </button>
        </div>
      </div>
      {text === null ? (
        <p>This is not text. Download it to open it with a program on your computer.</p>
      ) : text === '' ? (
        <p>This file is empty.</p>
      ) : (
        <pre className="log content" tabIndex={0} aria-label={`Content of ${name}`}>
          {text}
        </pre>
      )}
      {truncated && <p>This is only the beginning. Download it to see all of it.</p>}
    </section>
  )
}
