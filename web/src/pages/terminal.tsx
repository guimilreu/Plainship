import { FitAddon } from '@xterm/addon-fit'
import { type ITheme, Terminal as Xterm } from '@xterm/xterm'
import '@xterm/xterm/css/xterm.css'
import { useEffect, useRef, useState } from 'react'
import { ApiError, type AppStatus, api } from '../api'
import './terminal.css'

type Status = { is: 'opening' } | { is: 'open' } | { is: 'ended'; reason: string }

const FONT = "'Geist Mono Variable', ui-monospace, monospace"
/** More than this at once is refused by the server. */
const MAX_TYPED = 16_000
/** It is not always on, because it refuses what the emoji pickers insert. */
const READ_ALOUD = 'terminal-read-aloud'
const KEYS = [
  ['Esc', '\x1b'],
  ['Tab', '\t'],
  ['Ctrl C', '\x03'],
  ['Up', '\x1b[A'],
  ['Down', '\x1b[B'],
] as const

export default function Terminal({ app }: { app: AppStatus }) {
  const { name, up } = app
  const [status, setStatus] = useState<Status>({ is: 'opening' })
  const [attempt, setAttempt] = useState(0)
  /** One that ended stays on the screen until someone wants another. */
  const [wanted, setWanted] = useState(up)
  const place = useRef<HTMLDivElement>(null)
  const action = useRef<HTMLButtonElement>(null)
  const session = useRef<ReturnType<typeof start> | null>(null)
  const [readAloud, setReadAloud] = useState(() => localStorage.getItem(READ_ALOUD) !== null)

  useEffect(() => {
    if (!wanted) return
    setStatus({ is: 'opening' })
    const started = start(name, place.current!, setStatus, () => action.current?.focus())
    session.current = started
    return started.close
  }, [name, wanted, attempt])

  const toggle = (on: boolean) => {
    if (on) localStorage.setItem(READ_ALOUD, 'on')
    else localStorage.removeItem(READ_ALOUD)
    setReadAloud(on)
    session.current?.readAloud(on)
  }

  if (!wanted) {
    return up ? (
      <div className="empty">
        <button className="pill dark" onClick={() => setWanted(true)}>
          Open a terminal
        </button>
      </div>
    ) : (
      <p className="empty">{name} is not running. Start it to open a terminal inside it.</p>
    )
  }
  const texts = {
    opening: 'Opening a terminal.',
    open: `You are inside ${name}. What you change outside of its folders is gone with the next deploy.`,
  }
  return (
    <>
      <div className="terminal-bar">
        <p role="status">{status.is === 'ended' ? status.reason : texts[status.is]}</p>
        {status.is === 'ended' ? (
          <button
            ref={action}
            className="pill dark"
            disabled={!up}
            onClick={() => setAttempt(attempt + 1)}
          >
            Open a new one
          </button>
        ) : (
          <button ref={action} className="pill" onClick={() => setWanted(false)}>
            Close
          </button>
        )}
      </div>
      <div className="terminal-box">
        <div ref={place} />
      </div>
      <div className="row keys">
        {KEYS.map(([label, text]) => (
          <button
            key={label}
            className="pill"
            disabled={status.is !== 'open'}
            onClick={() => session.current?.type(text)}
          >
            {label}
          </button>
        ))}
      </div>
      <p className="fine" id="terminal-help">
        It ends when you leave this page. With the keyboard, Ctrl+Shift+Enter gets out of it.
      </p>
      <label className="check read-aloud">
        <input
          type="checkbox"
          checked={readAloud}
          onChange={(event) => toggle(event.target.checked)}
        />
        I use a screen reader
      </label>
    </>
  )
}

/** Shows a new terminal in `place` until it is closed. */
function start(
  name: string,
  place: HTMLElement,
  onStatus: (status: Status) => void,
  leave: () => void,
) {
  const sheets: CSSStyleSheet[] = []
  const terminal = new Xterm({
    cursorBlink: !matchMedia('(prefers-reduced-motion: reduce)').matches,
    fontFamily: FONT,
    fontSize: 13.5,
    lineHeight: 1.25,
    // The colors that a program chooses do not know about the theme.
    minimumContrastRatio: 4.5,
    screenReaderMode: localStorage.getItem(READ_ALOUD) !== null,
    scrollback: 5000,
    theme: theme(),
  })
  const fit = new FitAddon()
  terminal.loadAddon(fit)

  let id: string | null = null
  let source: EventSource | undefined
  let over = false
  let typed = ''
  let sending = false
  let number = 0

  const end = (reason: string) => {
    if (over) return
    over = true
    source?.close()
    terminal.options.disableStdin = true
    terminal.options.cursorBlink = false
    onStatus({ is: 'ended', reason })
  }

  /** One at a time and with a number, so everything arrives once and in order. */
  const send = async () => {
    if (sending || id === null) return
    sending = true
    while (typed && !over) {
      const text = firstOf(typed)
      try {
        await api.typeInTerminal(name, id, number, text)
        typed = typed.slice(text.length)
        number++
      } catch (err) {
        const status = err instanceof ApiError ? err.status : 0
        if (status === 404 || status === 401) break
        // The network is away, or the program does not read. What was typed
        // stays, and the server knows if it already has it.
        await new Promise((resolve) => setTimeout(resolve, 500))
      }
    }
    sending = false
  }
  const type = (text: string) => {
    if (over) return
    typed += text
    send()
  }

  const listen = (url: string) => {
    // It also goes on while the page is hidden, because it ends without anyone
    // listening. A browser that comes back says where it was.
    source = new EventSource(`${url}/output`)
    source.onmessage = (event) => {
      const shown = JSON.parse(event.data)
      if (shown.ended) {
        id = null
        end(shown.ended.reason)
        return
      }
      if (shown.text.restart) terminal.reset()
      terminal.write(shown.text.text)
    }
    source.onerror = () => {
      if (source?.readyState !== EventSource.CLOSED) return
      end('The connection to this terminal was lost.')
      api.session().then(
        (session) => session.status !== 'signed_in' && dispatchEvent(new Event('signed-out')),
        () => {},
      )
    }
  }

  // Not only when it still seems open, because a page that goes away loses its
  // connection before it hears that it does.
  const forget = () => {
    if (id !== null) fetch(api.terminalUrl(name, id), { method: 'DELETE', keepalive: true })
    id = null
  }
  const leavePage = () => {
    forget()
    end('It ended when you left the page.')
  }

  const resized = new ResizeObserver(() => fit.fit())
  const themed = new MutationObserver(() => {
    terminal.options.theme = theme()
  })
  const system = matchMedia('(prefers-color-scheme: dark)')
  const systemThemed = () => {
    terminal.options.theme = theme()
  }

  const open = async () => {
    // It measures the letters when it begins.
    await document.fonts.load(`13.5px ${FONT}`).catch(() => {})
    if (over) return
    openWithoutInlineStyles(terminal, place, sheets)
    styleSpansWithoutAttributes(terminal)
    terminal.textarea?.setAttribute('aria-describedby', 'terminal-help')
    terminal.attachCustomKeyEventHandler((event) => {
      const { ctrlKey, key, metaKey, shiftKey } = event
      if (!ctrlKey || metaKey) return true
      if (shiftKey && key === 'Enter') {
        event.preventDefault()
        if (event.type === 'keydown') leave()
        return false
      }
      // The browser copies and pastes, as everywhere else.
      return !((key === 'c' && terminal.hasSelection()) || key.toLowerCase() === 'v')
    })
    fit.fit()
    resized.observe(place)
    themed.observe(document.documentElement, { attributeFilter: ['style'] })
    system.addEventListener('change', systemThemed)
    terminal.onData(type)
    if (matchMedia('(pointer: fine)').matches) terminal.focus()
    try {
      const { cols, rows } = terminal
      const opened = await api.openTerminal(name, cols, rows)
      id = opened.id
    } catch (err) {
      end(err instanceof ApiError ? err.message : 'Something went wrong. Try again.')
      return
    }
    if (over) {
      forget()
      return
    }
    const url = api.terminalUrl(name, id)
    const resize = () => {
      if (!over && id !== null) {
        api.resizeTerminal(name, id, terminal.cols, terminal.rows).catch(() => {})
      }
    }
    let timer: ReturnType<typeof setTimeout>
    terminal.onResize(() => {
      clearTimeout(timer)
      timer = setTimeout(resize, 100)
    })
    // Some programs only learn their size when it changes.
    resize()
    onStatus({ is: 'open' })
    listen(url)
    send()
  }
  addEventListener('pagehide', leavePage)
  open()

  const close = () => {
    forget()
    over = true
    source?.close()
    removeEventListener('pagehide', leavePage)
    system.removeEventListener('change', systemThemed)
    resized.disconnect()
    themed.disconnect()
    terminal.dispose()
    const kept = document.adoptedStyleSheets.filter((sheet) => !sheets.includes(sheet))
    document.adoptedStyleSheets = kept
  }
  const readAloud = (on: boolean) => {
    terminal.options.screenReaderMode = on
  }
  return { type, readAloud, close }
}

/** As much as fits in a request, without cutting a letter in two. */
function firstOf(text: string): string {
  if (text.length <= MAX_TYPED) return text
  const last = text.charCodeAt(MAX_TYPED - 1)
  return text.slice(0, last >= 0xd800 && last < 0xdc00 ? MAX_TYPED - 1 : MAX_TYPED)
}

/**
 * The security policy of the panel refuses `<style>` elements, and xterm makes
 * some when it opens. It gets elements that write into constructed style sheets
 * instead, which scripts of the panel can use. The option of xterm for another
 * document does not reach all of them.
 */
function openWithoutInlineStyles(terminal: Xterm, place: HTMLElement, sheets: CSSStyleSheet[]) {
  const original = document.createElement
  document.createElement = (tag: string, options?: ElementCreationOptions) => {
    if (tag !== 'style') return original.call(document, tag, options)
    const sheet = new CSSStyleSheet()
    sheets.push(sheet)
    const element = original.call(document, 'template')
    Object.defineProperty(element, 'textContent', {
      set: (css: string) => sheet.replaceSync(css),
    })
    return element
  }
  try {
    terminal.open(place)
  } finally {
    document.createElement = original
  }
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, ...sheets]
}

/**
 * The policy also refuses `style` attributes, which xterm uses for colors that
 * are not in the theme. Setting the same through the style object is allowed.
 */
function styleSpansWithoutAttributes(terminal: Xterm) {
  const { _core } = terminal as unknown as {
    _core: { _renderService: { _renderer: { value: { _rowFactory: object } } } }
  }
  Object.assign(_core._renderService._renderer.value._rowFactory, {
    _addStyle: (element: HTMLElement, style: string) => {
      element.style.cssText += style
    },
  })
}

/** The colors of the panel, as they are right now. */
function theme(): ITheme {
  const probe = document.createElement('i')
  document.body.append(probe)
  const color = (value: string) => {
    probe.style.color = value
    return getComputedStyle(probe).color
  }
  const ink = color('var(--ink)')
  const accent = color('var(--accent)')
  const mist = color('var(--mist)')
  const soft = color('var(--soft)')
  const [red, green, yellow, blue] = ['--bad', '--run', '--warn', '--go'].map((name) =>
    color(`var(${name})`),
  )
  // Two of the colors that apps get.
  const [magenta, cyan] = ['#c2447a', '#0f8a7e']
  const colors: ITheme = {
    background: mist,
    foreground: ink,
    cursor: accent,
    cursorAccent: color('var(--on-accent)'),
    selectionBackground: accent.replace('rgb(', 'rgba(').replace(')', ', 0.45)'),
    scrollbarSliderBackground: color('var(--mist-2)'),
    scrollbarSliderHoverBackground: soft,
    scrollbarSliderActiveBackground: soft,
    black: color('var(--panel)'),
    brightBlack: soft,
    red,
    brightRed: red,
    green,
    brightGreen: green,
    yellow,
    brightYellow: yellow,
    blue,
    brightBlue: blue,
    magenta,
    brightMagenta: magenta,
    cyan,
    brightCyan: cyan,
    white: soft,
    brightWhite: ink,
  }
  probe.remove()
  return colors
}
