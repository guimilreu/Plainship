import { ChatCircleDotsIcon, MagnifyingGlassIcon } from '@phosphor-icons/react'
import {
  type ReactNode,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { type Approval, assistant } from './api'
import { Chat } from './chat'
import './assistant.css'

interface Assistant {
  open: boolean
  setOpen: (open: boolean) => void
  /** Everything that waits for a person, also from other programs. */
  approvals: Approval[]
  refreshApprovals: () => void
  /** Opens a new conversation with this question, ready to send. */
  ask: (question: string) => void
}

const Context = createContext<Assistant | null>(null)

export function useAssistant(): Assistant {
  const context = useContext(Context)
  if (!context) throw new Error('This needs an AssistantProvider.')
  return context
}

const OPEN = 'plainship-assistant-open'

/** Keeps the assistant next to the pages, so that it stays when they change. */
export function AssistantProvider({ children }: { children: ReactNode }) {
  const [open, setOpen] = useState(() => sessionStorage.getItem(OPEN) === 'yes')
  const [approvals, setApprovals] = useState<Approval[]>([])
  const [question, setQuestion] = useState<{ text: string } | null>(null)
  /** What had the focus before, which gets it back. */
  const before = useRef<Element | null>(null)

  const change = useCallback((open: boolean) => {
    sessionStorage.setItem(OPEN, open ? 'yes' : 'no')
    if (open) before.current = document.activeElement
    setOpen(open)
    if (!open && before.current instanceof HTMLElement && before.current.isConnected) {
      const last = before.current
      requestAnimationFrame(() => last.focus({ preventScroll: true }))
    }
  }, [])

  const refreshApprovals = useCallback(() => {
    // Without an answer the ones from before are still the best guess.
    assistant.approvals().then(setApprovals, () => {})
  }, [])
  useEffect(() => {
    refreshApprovals()
    const timer = setInterval(() => document.hidden || refreshApprovals(), 10_000)
    document.addEventListener('visibilitychange', refreshApprovals)
    return () => {
      clearInterval(timer)
      document.removeEventListener('visibilitychange', refreshApprovals)
    }
  }, [refreshApprovals])

  useEffect(() => {
    const press = (event: KeyboardEvent) => {
      const isShortcut = (event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey
      if (!isShortcut || event.key.toLowerCase() !== 'i') return
      event.preventDefault()
      change(!open)
    }
    addEventListener('keydown', press)
    return () => removeEventListener('keydown', press)
  }, [open, change])

  const ask = useCallback(
    (text: string) => {
      setQuestion({ text })
      change(true)
    },
    [change],
  )
  const value = useMemo(
    () => ({ open, setOpen: change, approvals, refreshApprovals, ask }),
    [open, change, approvals, refreshApprovals, ask],
  )
  return (
    <Context value={value}>
      <div className={open ? 'with-assistant' : undefined}>
        {children}
        {open && <Chat question={question} onQuestionTaken={() => setQuestion(null)} />}
      </div>
    </Context>
  )
}

const isApple = /Mac|iP(hone|ad)/.test(navigator.platform)

export function AssistantButton() {
  const { open, setOpen, approvals } = useAssistant()
  const waiting = approvals.length > 0
  return (
    <button
      className="pill ask"
      onClick={() => setOpen(!open)}
      aria-expanded={open}
      aria-label={waiting ? 'Ask the assistant. It is waiting for you.' : 'Ask the assistant'}
      title={`Ask the assistant (${isApple ? '⌘' : 'Ctrl+'}I)`}
    >
      <ChatCircleDotsIcon weight="fill" />
      <span>Ask</span>
      {waiting && <i aria-hidden="true" />}
    </button>
  )
}

/** For where something went wrong. The question says what and when. */
export function FindOut({ question, className }: { question: string; className: string }) {
  const { ask } = useAssistant()
  return (
    <button className={`pill ${className}`} onClick={() => ask(question)}>
      <MagnifyingGlassIcon weight="bold" />
      Find out what happened
    </button>
  )
}
