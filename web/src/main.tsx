import '@fontsource-variable/geist-mono'
import '@fontsource-variable/mona-sans/wdth.css'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { App } from './app'
import './styles.css'
import { applySavedTheme } from './theme'

applySavedTheme()

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
