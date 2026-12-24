import { useEffect, useState } from 'react'

// `theme.js` reads it too.
const KEY = 'plainship-theme'
const system = matchMedia('(prefers-color-scheme: dark)')

/** Follows the system until someone chooses. */
export function useTheme(): [dark: boolean, setDark: (dark: boolean) => void] {
  const [theme, setTheme] = useState(() => localStorage.getItem(KEY))
  const [systemDark, setSystemDark] = useState(system.matches)

  useEffect(() => {
    const update = () => setSystemDark(system.matches)
    system.addEventListener('change', update)
    return () => system.removeEventListener('change', update)
  }, [])

  const setDark = (dark: boolean) => {
    const next = dark ? 'dark' : 'light'
    localStorage.setItem(KEY, next)
    document.documentElement.style.colorScheme = next
    setTheme(next)
  }
  return [theme ? theme === 'dark' : systemDark, setDark]
}
