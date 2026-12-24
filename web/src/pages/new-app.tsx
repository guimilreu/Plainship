import { RocketLaunchIcon } from '@phosphor-icons/react'
import { type FormEvent, useCallback, useState } from 'react'
import { Link } from 'wouter'
import { api } from '../api'
import { useAction, useLive, useTitle } from '../hooks'
import { Panel, type Pose } from '../panel'
import { STEPS, memory } from '../status'

const MEMORY = [256, 512, 1024, 2048]

/** `ghcr.io/acme/My_Shop:2` suggests `my-shop`. */
const suggestName = (image: string) =>
  (image.split('/').pop() ?? '')
    .replace(/[:@].*$/, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^[^a-z]+|-+$/g, '')
    .slice(0, 32)

type Stage = 'image' | 'name' | 'launching' | 'launched'

export function NewApp() {
  const { overview } = useLive()
  const { busy, error, run } = useAction()
  const [stage, setStage] = useState<Stage>('image')
  const [image, setImage] = useState('')
  const [name, setName] = useState('')
  const [memoryMb, setMemoryMb] = useState(512)
  useTitle('New app')

  const app = overview?.apps.find((app) => app.name === name)
  const taken = stage === 'name' && app !== undefined
  const failed = stage === 'launching' && app?.state !== 'running' && app?.state !== 'deploying'

  const chooseImage = (event: FormEvent) => {
    event.preventDefault()
    setName(suggestName(image))
    setStage('name')
  }
  const launch = async (event: FormEvent) => {
    event.preventDefault()
    if (await run(() => api.create(name, image, memoryMb))) setStage('launching')
  }
  const launched = useCallback(() => setStage('launched'), [])

  let pose: Pose = 'waiting'
  if (stage === 'launching' && app) {
    pose = app.state === 'running' ? 'launching' : failed ? 'crashed' : 'warming'
  }

  return (
    <Panel pose={stage === 'launched' ? 'gone' : pose} centered onLaunched={launched}>
      {stage === 'image' && (
        <form onSubmit={chooseImage}>
          <h1 data-clear>
            <label htmlFor="image">What are we launching?</label>
          </h1>
          <input
            id="image"
            className="entry"
            value={image}
            onChange={(event) => setImage(event.target.value)}
            placeholder="nginx or ghcr.io/user/app:1.2"
            autoCapitalize="none"
            autoComplete="off"
            spellCheck={false}
            required
            autoFocus
          />
          <p data-clear>Enter the name of a public Docker image.</p>
          <div className="row">
            <Link href="/" className="pill ghost">
              Cancel
            </Link>
            <button className="pill hot">Continue</button>
          </div>
        </form>
      )}
      {stage === 'name' && (
        <form onSubmit={launch}>
          <h1 data-clear>
            <label htmlFor="name">Give it a name</label>
          </h1>
          <input
            id="name"
            className="entry"
            value={name}
            onChange={(event) => setName(event.target.value)}
            aria-describedby="name-hint"
            aria-invalid={taken || error !== null}
            autoCapitalize="none"
            autoComplete="off"
            spellCheck={false}
            maxLength={32}
            required
            autoFocus
          />
          <p data-clear id="name-hint" role={error || taken ? 'alert' : undefined}>
            {taken
              ? `You already have an app called ${name}.`
              : (error ?? 'Lowercase letters, numbers, and hyphens.')}
          </p>
          <fieldset className="segments">
            <legend className="visually-hidden">Memory limit</legend>
            {MEMORY.map((mb) => (
              <label key={mb}>
                <input
                  type="radio"
                  name="memory"
                  checked={memoryMb === mb}
                  onChange={() => setMemoryMb(mb)}
                />
                {memory(mb)}
              </label>
            ))}
          </fieldset>
          <div className="row">
            <button type="button" className="pill ghost" onClick={() => setStage('image')}>
              Back
            </button>
            <button className="pill hot" disabled={busy || taken}>
              <RocketLaunchIcon weight="fill" />
              Launch
            </button>
          </div>
        </form>
      )}
      {stage === 'launching' && !(app && failed) && (
        <div role="status">
          <h1 data-clear>Launching {name}</h1>
          <p data-clear>{app?.step ? STEPS[app.step] : 'Getting ready'}</p>
        </div>
      )}
      {stage === 'launching' && app && failed && (
        <div role="alert">
          <h1 data-clear>{name} did not launch</h1>
          <p data-clear>{app.reason}</p>
          <div className="row">
            <Link href={`/apps/${name}/settings`} className="pill ghost">
              Change the image
            </Link>
            <button className="pill hot" disabled={busy} onClick={() => run(() => api.deploy(name))}>
              Try again
            </button>
          </div>
        </div>
      )}
      {stage === 'launched' && (
        <div role="status" className="lower">
          <h1 data-clear>{name} is running</h1>
          <p data-clear>Plainship starts it again if it ever stops on its own.</p>
          <div className="row">
            <Link href="/" className="pill ghost">
              All apps
            </Link>
            <Link href={`/apps/${name}`} className="pill hot">
              Open {name}
            </Link>
          </div>
        </div>
      )}
    </Panel>
  )
}
