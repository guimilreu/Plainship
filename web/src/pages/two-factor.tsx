import { type FormEvent, useCallback, useEffect, useMemo, useState } from 'react'
import { encode } from 'uqr'
import { type TwoFactor as Status, type TwoFactorKey, api } from '../api'
import { ErrorText, Field, verbatim } from '../form'
import { useAction } from '../hooks'
import './security.css'

export function TwoFactor() {
  const [status, setStatus] = useState<Status | null>(null)
  const [key, setKey] = useState<TwoFactorKey | null>(null)
  const [codes, setCodes] = useState<string[] | null>(null)
  const [done, setDone] = useState<string | null>(null)
  const { busy, error, run, forget } = useAction()
  const load = useCallback(async () => setStatus(await api.twoFactor()), [])
  useEffect(() => {
    run(load)
  }, [run, load])

  const start = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const password = String(new FormData(event.currentTarget).get('password'))
    setDone(null)
    run(async () => setKey(await api.startTwoFactor(password)))
  }
  const confirm = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const code = String(new FormData(event.currentTarget).get('code'))
    run(async () => {
      const { recovery_codes } = await api.confirmTwoFactor(code)
      setCodes(recovery_codes)
      setKey(null)
      await load()
    })
  }
  const change = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const password = String(new FormData(event.currentTarget).get('password'))
    const turnOff = (event.nativeEvent as SubmitEvent).submitter?.getAttribute('value') === 'off'
    setDone(null)
    run(async () => {
      if (turnOff) {
        await api.turnOffTwoFactor(password)
        setDone('Two-factor sign-in is off.')
      } else {
        setCodes((await api.renewRecoveryCodes(password)).recovery_codes)
      }
      await load()
    })
  }

  const title = <h2>Two-factor sign-in</h2>
  if (codes) {
    return (
      <section className="card">
        {title}
        <RecoveryCodes codes={codes} onDone={() => setCodes(null)} />
      </section>
    )
  }
  if (!status) {
    return (
      error && (
        <section className="card">
          {title}
          <ErrorText text={error} />
          <button className="pill" onClick={() => run(load)}>
            Try again
          </button>
        </section>
      )
    )
  }
  if (key) {
    return (
      <form className="card" onSubmit={confirm} key="confirm">
        {title}
        <div className="setup">
          <QrCode text={addressOf(key)} />
          <div>
            <p>Scan this with your authenticator app. If you cannot, write this key in it:</p>
            <div className="code">{key.secret.match(/.{4}/g)!.join(' ')}</div>
          </div>
        </div>
        <Field
          label="Code"
          hint="The 6 digits that the app shows now. Turning it on signs you out everywhere else, and ends the access of MCP clients."
          name="code"
          inputMode="numeric"
          required
          autoFocus
          {...verbatim}
          autoComplete="one-time-code"
        />
        <ErrorText text={error} />
        <div className="save">
          <button className="pill dark" disabled={busy}>
            Turn on
          </button>
          <button
            type="button"
            className="pill"
            onClick={() => {
              setKey(null)
              forget()
            }}
          >
            Cancel
          </button>
        </div>
      </form>
    )
  }

  const password = (
    <Field
      label="Your password"
      name="password"
      type="password"
      autoComplete="current-password"
      required
    />
  )
  if (!status.enabled) {
    return (
      <form className="card" onSubmit={start} key="off">
        {title}
        <p>
          Asks for a code from an app on your phone after the password, so that the password alone
          opens nothing. Any authenticator app works, and many password managers too.
        </p>
        {password}
        <ErrorText text={error} />
        <div className="save">
          <button className="pill dark" disabled={busy}>
            Set up
          </button>
          <small role="status">{done}</small>
        </div>
      </form>
    )
  }
  const left = status.recovery_codes
  return (
    <form className="card" onSubmit={change} key="on">
      {title}
      <p>
        It is on. You have {left === 0 ? 'no' : left} recovery {left === 1 ? 'code' : 'codes'} left
        {left > 3 ? '.' : ', so make new ones soon.'}
      </p>
      {password}
      <ErrorText text={error} />
      <div className="save">
        <button className="pill dark" disabled={busy}>
          Make new recovery codes
        </button>
        <button className="pill" value="off" disabled={busy}>
          Turn off
        </button>
      </div>
    </form>
  )
}

function RecoveryCodes({ codes, onDone }: { codes: string[]; onDone: () => void }) {
  const [copied, setCopied] = useState<string | null>(null)
  const text = `${codes.join('\n')}\n`
  const copy = () =>
    // Without HTTPS the browser refuses.
    (navigator.clipboard?.writeText(text) ?? Promise.reject()).then(
      () => setCopied('Copied.'),
      () => setCopied('The browser did not allow it. Select the codes and copy them.'),
    )
  const download = () => {
    const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }))
    const link = document.createElement('a')
    link.href = url
    link.download = 'plainship-recovery-codes.txt'
    link.click()
    URL.revokeObjectURL(url)
  }
  return (
    <>
      <p>
        These recovery codes sign you in when you do not have your phone. Each one works once. Keep
        them somewhere safe, because they are not shown again.
      </p>
      <ul className="recovery code" aria-label="Recovery codes">
        {codes.map((code) => (
          <li key={code}>{code}</li>
        ))}
      </ul>
      <div className="save">
        <button type="button" className="pill dark" onClick={onDone}>
          I saved them
        </button>
        <button type="button" className="pill" onClick={copy}>
          Copy
        </button>
        <button type="button" className="pill" onClick={download}>
          Download
        </button>
        <small role="status">{copied}</small>
      </div>
    </>
  )
}

/** What authenticator apps read. */
function addressOf({ account, secret }: TwoFactorKey) {
  return `otpauth://totp/Plainship:${encodeURIComponent(account)}?secret=${secret}&issuer=Plainship`
}

function QrCode({ text }: { text: string }) {
  const { size, path } = useMemo(() => {
    const { size, data } = encode(text, { ecc: 'M', border: 4 })
    const squares = data.flatMap((row, y) =>
      row.map((isDark, x) => (isDark ? `M${x} ${y}h1v1h-1z` : '')),
    )
    return { size, path: squares.join('') }
  }, [text])
  return (
    <svg
      className="qr"
      viewBox={`0 0 ${size} ${size}`}
      role="img"
      aria-label="QR code for your authenticator app"
      shapeRendering="crispEdges"
    >
      <path fill="currentColor" d={path} />
    </svg>
  )
}
