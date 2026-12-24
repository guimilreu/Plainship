import { GearSixIcon, MoonIcon, PlusIcon, SignOutIcon, SquaresFourIcon, SunIcon } from '@phosphor-icons/react'
import type { ReactNode } from 'react'
import { Link, useRoute } from 'wouter'
import { api } from './api'
import { useAction, useLive } from './hooks'
import { Ship } from './ship'
import { useTheme } from './theme'

interface Props {
  onSignedOut: () => void
  children: ReactNode
}

export function Layout({ onSignedOut, children }: Props) {
  const { connected, overview } = useLive()
  const [adding] = useRoute('/new')
  const [settings] = useRoute('/settings')
  const { run } = useAction()
  const signOut = async () => {
    if (await run(api.signOut)) onSignedOut()
  }

  return (
    <div className="page">
      <header className="top">
        <Link href="/" className="brand wide" aria-label="Plainship, all apps">
          <Ship />
          <span>Plainship</span>
        </Link>
        <nav aria-label="Main">
          <Link href="/" className="pill" aria-label="Apps" aria-current={adding || settings ? undefined : 'page'}>
            <SquaresFourIcon weight="fill" />
            <span>Apps</span>
          </Link>
          <Link
            href="/new"
            className="pill icon"
            aria-label="New app"
            aria-current={adding ? 'page' : undefined}
          >
            <PlusIcon weight="bold" />
          </Link>
        </nav>
        <div className="row end">
          <Link
            href="/settings"
            className="pill icon"
            aria-label="Settings"
            title="Settings"
            aria-current={settings ? 'page' : undefined}
          >
            <GearSixIcon weight="fill" />
          </Link>
          <ThemeButton />
          <button className="pill icon" onClick={signOut} aria-label="Sign out" title="Sign out">
            <SignOutIcon weight="bold" />
          </button>
        </div>
      </header>
      {!connected && overview && (
        <p className="notice" role="status">
          Connection lost. Trying again. What you see may be out of date.
        </p>
      )}
      <main>{children}</main>
    </div>
  )
}

function ThemeButton() {
  const [dark, setDark] = useTheme()
  const label = `Switch to ${dark ? 'light' : 'dark'} mode`
  return (
    <button
      className="pill icon"
      onClick={() => setDark(!dark)}
      aria-label={label}
      title={label}
    >
      {dark ? <SunIcon weight="fill" /> : <MoonIcon weight="fill" />}
    </button>
  )
}
