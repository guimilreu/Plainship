import {
  ArrowLeftIcon,
  ArrowUpIcon,
  CaretRightIcon,
  ClockCounterClockwiseIcon,
  NotePencilIcon,
  StopIcon,
  TrashIcon,
  XIcon,
} from '@phosphor-icons/react'
import {
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react'
import { Link, useLocation, useRoute } from 'wouter'
import { ApiError } from '../api'
import { Confirm, ErrorText } from '../form'
import { listen, useAction, useLive } from '../hooks'
import { Ship } from '../ship'
import { ago } from '../status'
import { useAssistant } from '.'
import {
  type Activity,
  type Approval,
  type Conversation,
  type Item,
  type Listed,
  type Request,
  assistant,
} from './api'
import { Markdown } from './markdown'

const LAST = 'plainship-assistant-conversation'
const DRAFT = 'plainship-assistant-draft'

interface Props {
  /** To put in a new conversation. */
  question: { text: string } | null
  onQuestionTaken: () => void
}

/** A sheet over the page on a phone, and next to it where there is room. */
const PHONE = '(max-width: 720px)'

export function Chat({ question, onQuestionTaken }: Props) {
  const { setOpen, approvals, refreshApprovals } = useAssistant()
  const [id, setId] = useState<number | null>(() => Number(sessionStorage.getItem(LAST)) || null)
  const [listing, setListing] = useState(false)
  const [draft, setDraft] = useState(() => sessionStorage.getItem(DRAFT) ?? '')
  const [ready, setReady] = useState<boolean | null>(null)
  const { error, run, forget } = useAction()
  const field = useRef<HTMLTextAreaElement>(null)
  const panel = useRef<HTMLElement>(null)
  const [location] = useLocation()
  const isPhone = useMedia(PHONE)

  const show = useCallback(
    (id: number | null) => {
      if (id === null) sessionStorage.removeItem(LAST)
      else sessionStorage.setItem(LAST, String(id))
      forget()
      setId(id)
      setListing(false)
    },
    [forget],
  )
  const { conversation, gone } = useConversation(id)
  useEffect(() => {
    if (gone) show(null)
  }, [gone, show])
  useEffect(() => sessionStorage.setItem(DRAFT, draft), [draft])

  // Somebody can connect a model on the page next to it.
  const check = useCallback(() => {
    assistant.settings().then(
      ({ connection }) => setReady(connection !== null),
      () => {},
    )
  }, [])
  useEffect(() => {
    check()
    addEventListener('assistant-changed', check)
    return () => removeEventListener('assistant-changed', check)
  }, [check])

  useEffect(() => {
    if (!question) return
    show(null)
    setDraft(question.text)
    onQuestionTaken()
  }, [question, onQuestionTaken, show])

  useEffect(() => {
    // On a phone the field brings a keyboard, which hides half of the answer.
    const isTouch = matchMedia('(pointer: coarse)').matches
    const target = listing || isTouch ? null : field.current
    ;(target ?? panel.current)?.focus()
  }, [id, listing, ready, draft === ''])

  // On a phone it covers the page, which must not be reached through it.
  useEffect(() => {
    const page = document.querySelector<HTMLElement>('.page')
    if (!page || !isPhone) return
    page.inert = true
    return () => {
      page.inert = false
    }
  }, [isPhone])
  // Following a link is leaving the sheet that covers it.
  const last = useRef(location)
  useEffect(() => {
    if (last.current === location) return
    last.current = location
    if (isPhone) setOpen(false)
  }, [isPhone, location, setOpen])

  const activity = conversation?.activity ?? 'idle'
  useEffect(refreshApprovals, [activity, refreshApprovals])

  const [secret, setSecret] = useState(false)
  const [sending, setSending] = useState(false)
  const send = async (text: string, anyway = false) => {
    if (sending || !text.trim()) return
    setSending(true)
    setSecret(false)
    await run(async () => {
      const said = { text, page: location, clock: clock(), anyway }
      const sent = await (id === null ? assistant.start(said) : assistant.say(id, said))
      if ('looks_secret' in sent) {
        setDraft(text)
        setSecret(true)
        return
      }
      setDraft('')
      if (sent.id !== id) show(sent.id)
    })
    setSending(false)
  }

  const others = approvals.filter(({ conversation_id }) => conversation_id !== id || id === null)
  const close = (
    <button
      className="pill icon"
      onClick={() => setOpen(false)}
      aria-label="Close the assistant"
      title="Close"
    >
      <XIcon weight="bold" />
    </button>
  )

  return (
    <aside
      className="assistant"
      ref={panel}
      tabIndex={-1}
      aria-label="Assistant"
      role={isPhone ? 'dialog' : undefined}
      aria-modal={isPhone || undefined}
      onKeyDown={(event) => event.key === 'Escape' && setOpen(false)}
    >
      {listing ? (
        <>
          <header>
            <button
              className="pill icon"
              onClick={() => setListing(false)}
              aria-label="Back to the conversation"
              title="Back"
            >
              <ArrowLeftIcon weight="bold" />
            </button>
            <h2>Conversations</h2>
            {close}
          </header>
          <History
            onOpen={show}
            onRemoved={(removed) => {
              // The button that had the focus is gone.
              panel.current?.focus()
              if (removed === id) {
                sessionStorage.removeItem(LAST)
                setId(null)
              }
            }}
          />
        </>
      ) : (
        <>
          <header>
            <h2 title={conversation?.title}>{conversation?.title || 'Assistant'}</h2>
            {id !== null && (
              <button
                className="pill icon"
                onClick={() => show(null)}
                aria-label="New conversation"
                title="New conversation"
              >
                <NotePencilIcon weight="bold" />
              </button>
            )}
            <button
              className="pill icon"
              onClick={() => setListing(true)}
              aria-label="Earlier conversations"
              title="Earlier conversations"
            >
              <ClockCounterClockwiseIcon weight="bold" />
            </button>
            {close}
          </header>
          {others.length > 0 && <Others approvals={others} onOpen={show} />}
          {id === null ? (
            <Welcome ready={ready} onPick={(text) => void send(text)} />
          ) : (
            <Messages conversation={conversation} />
          )}
          <footer>
            {secret && (
              <Secret
                onCancel={() => {
                  setSecret(false)
                  field.current?.focus()
                }}
                onSend={() => void send(draft, true)}
              />
            )}
            <ErrorText text={error} />
            {ready !== false && (
              <Composer
                ref={field}
                draft={draft}
                onDraft={setDraft}
                activity={activity}
                sending={sending}
                onSend={() => void send(draft)}
                onStop={() => id !== null && void run(() => assistant.stop(id))}
              />
            )}
          </footer>
        </>
      )}
    </aside>
  )
}

function useMedia(query: string): boolean {
  const [matches, setMatches] = useState(() => matchMedia(query).matches)
  useEffect(() => {
    const media = matchMedia(query)
    const update = () => setMatches(media.matches)
    media.addEventListener('change', update)
    return () => media.removeEventListener('change', update)
  }, [query])
  return matches
}

/** The time where the person is, because "this morning" depends on it. */
const clock = () =>
  new Intl.DateTimeFormat('en-GB', {
    weekday: 'long',
    day: 'numeric',
    month: 'long',
    year: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
    timeZoneName: 'longOffset',
  }).format()

/** Follows a conversation. The server sends all of it again after a gap. */
function useConversation(id: number | null) {
  const [conversation, setConversation] = useState<Conversation | null>(null)
  const [gone, setGone] = useState(false)
  useEffect(() => {
    setConversation(null)
    setGone(false)
    if (id === null) return
    const change = (update: (now: Conversation) => Conversation) =>
      setConversation((now) => now && update(now))
    // Words come faster than a screen can show them.
    let words = ''
    let frame = 0
    const flush = () => {
      cancelAnimationFrame(frame)
      frame = 0
      const added = words
      words = ''
      if (added) change((now) => ({ ...now, words: now.words + added }))
    }
    const stop = listen(() => assistant.liveUrl(id), {
      message: () => {},
      lost: () => {
        assistant.conversations().then(
          (all) => all.some((one) => one.id === id) || setGone(true),
          () => {},
        )
      },
      events: {
        conversation: (event) => {
          words = ''
          setConversation(JSON.parse(event.data))
        },
        words: (event) => {
          words += JSON.parse(event.data)
          frame ||= requestAnimationFrame(flush)
        },
        item: (event) => {
          flush()
          const item: Item = JSON.parse(event.data)
          change((now) => ({
            ...now,
            // A step of the model takes the place of the words in it.
            words: item.kind === 'text' ? '' : now.words,
            items: now.items.some(({ id }) => id === item.id)
              ? now.items.map((old) => (old.id === item.id ? item : old))
              : [...now.items, item],
          }))
        },
        activity: (event) => {
          flush()
          const activity: Activity = JSON.parse(event.data)
          change((now) => ({ ...now, activity }))
        },
      },
    })
    return () => {
      cancelAnimationFrame(frame)
      stop()
    }
  }, [id])
  return { conversation, gone }
}

function Messages({ conversation }: { conversation: Conversation | null }) {
  const box = useRef<HTMLDivElement>(null)
  /** Until the person scrolls up to read something. */
  const follows = useRef(true)
  useLayoutEffect(() => {
    if (follows.current) box.current?.scrollTo({ top: box.current.scrollHeight })
  }, [conversation])
  // The keyboard of a phone takes half of the room.
  const isLoaded = conversation !== null
  useEffect(() => {
    const element = box.current
    if (!element || !isLoaded) return
    const observer = new ResizeObserver(() => {
      if (follows.current) element.scrollTo({ top: element.scrollHeight })
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [isLoaded])
  if (!conversation) return <div className="messages" aria-busy="true" />
  const { items, words, activity } = conversation
  const last = items.at(-1)
  const isThinking =
    activity === 'working' && !words && !(last?.kind === 'tool' && last.state === 'running')
  return (
    <div
      className="messages"
      ref={box}
      role="log"
      aria-label="Messages"
      aria-busy={activity === 'working'}
      tabIndex={0}
      onScroll={({ currentTarget: { scrollTop, scrollHeight, clientHeight } }) => {
        follows.current = scrollHeight - scrollTop - clientHeight < 60
      }}
    >
      {items.map((item) => (
        <Message key={item.id} item={item} />
      ))}
      {words && (
        <div className="said">
          <Markdown text={words} />
        </div>
      )}
      {isThinking && (
        <p className="thinking">
          <i />
          <i />
          <i />
          <span className="visually-hidden">Thinking</span>
        </p>
      )}
    </div>
  )
}

function Message({ item }: { item: Item }) {
  switch (item.kind) {
    case 'user':
      return (
        <p className="mine">
          <span className="visually-hidden">You: </span>
          {item.text}
        </p>
      )
    case 'text':
      return (
        <div className="said">
          <Markdown text={item.text} />
        </div>
      )
    case 'note':
      return <p className="note">{item.text}</p>
    case 'tool':
      return item.state === 'waiting' && item.approval ? (
        <Ask title={item.title} request={item.approval} />
      ) : (
        <Tool item={item} />
      )
  }
}

const ENDINGS = {
  running: 'In progress',
  waiting: 'Waiting for you',
  done: '',
  failed: 'Did not work',
  refused: 'Not done',
  stopped: 'Stopped',
}

function Tool({ item }: { item: Extract<Item, { kind: 'tool' }> }) {
  const [open, setOpen] = useState(false)
  const details = item.approval?.details ?? []
  const ending = ENDINGS[item.state]
  return (
    <div className="tool" data-state={item.state} data-level={item.level}>
      <button onClick={() => setOpen(!open)} aria-expanded={open}>
        <i aria-hidden="true" />
        <span>{item.title}</span>
        {ending && <small>{ending}</small>}
        <CaretRightIcon weight="bold" />
      </button>
      {open && (
        <div className="opened">
          <Details details={details} />
          <pre tabIndex={0} aria-label={`Answer to: ${item.title}`}>
            {readable(item.output) || 'There is no answer yet.'}
          </pre>
        </div>
      )}
    </div>
  )
}

/** Most answers are JSON in one line. */
function readable(output: string): string {
  try {
    const value: unknown = JSON.parse(output)
    return typeof value === 'object' ? JSON.stringify(value, null, 2) : output
  } catch {
    return output
  }
}

function Details({ details }: { details: Request['details'] }) {
  if (details.length === 0) return null
  return (
    <dl>
      {details.map(([name, value], index) => (
        <div key={index}>
          <dt>{name}</dt>
          <dd tabIndex={value.length > 300 ? 0 : undefined}>{value}</dd>
        </div>
      ))}
    </dl>
  )
}

interface AskProps {
  title: string
  request: Request
  /** The program that asks, when it is not the assistant. */
  program?: string
}

/** What will run, and the only two buttons that decide about it. */
function Ask({ title, request, program }: AskProps) {
  const { refreshApprovals } = useAssistant()
  const { busy, error, run } = useAction()
  const [outcome, setOutcome] = useState<{ ok: boolean; text: string } | null>(null)
  const [shown] = useState(Date.now)
  const card = useRef<HTMLElement>(null)
  const decide = (action: () => Promise<unknown>) => async () => {
    // It can appear right under a finger that was about to do something else.
    if (Date.now() - shown < 500) return
    const panel = card.current?.closest<HTMLElement>('.assistant')
    if (!(await run(action))) return
    refreshApprovals()
    // The button that had the focus goes away.
    panel?.focus()
  }
  if (outcome) {
    return (
      <p className="note" role="status">
        {title}. {outcome.ok ? 'Done.' : `It did not work. ${outcome.text}`}
      </p>
    )
  }
  return (
    <section className="decide" aria-label={`${title}. Waiting for you.`} ref={card}>
      {program && <p className="who">{program} asks</p>}
      <h3>{title}?</h3>
      <p>{request.warning}</p>
      <Details details={request.details} />
      <ErrorText text={error} />
      <div className="row">
        <button
          className="pill hot"
          disabled={busy}
          onClick={decide(async () => {
            const outcome = await assistant.confirm(request.id)
            // In a conversation, the assistant says it.
            if (program) setOutcome(outcome)
          })}
        >
          {busy ? 'Working on it' : 'Confirm'}
        </button>
        <button
          className="pill ghost"
          disabled={busy}
          onClick={decide(() => assistant.cancel(request.id))}
        >
          Cancel
        </button>
      </div>
    </section>
  )
}

/** Requests that are not part of the conversation on the screen. */
function Others({ approvals, onOpen }: { approvals: Approval[]; onOpen: (id: number) => void }) {
  return (
    <div className="others">
      {approvals.map((approval) => {
        const { id, title, program, conversation_id } = approval
        if (conversation_id === null) {
          return <Ask key={id} title={title} request={approval} program={program ?? 'A program'} />
        }
        return (
          <button key={id} className="elsewhere" onClick={() => onOpen(conversation_id)}>
            <span>
              <strong>{title}</strong>
              <small>Another conversation waits for you</small>
            </span>
            <CaretRightIcon weight="bold" />
          </button>
        )
      })}
    </div>
  )
}

function Welcome({ ready, onPick }: { ready: boolean | null; onPick: (text: string) => void }) {
  const suggestions = useSuggestions()
  if (ready === null) return <div className="messages" aria-busy="true" />
  if (!ready) {
    return (
      <div className="messages welcome">
        <Ship />
        <h3>Run your server by talking</h3>
        <p>
          Say what you want in your own words, and the assistant does it: put an app online, find
          out why one stopped, or connect a domain.
        </p>
        <p>
          It uses a model of your choice, with your own key. Passwords and variables stay on this
          server, and it asks before it deletes anything.
        </p>
        <Link href="/settings#assistant" className="pill hot">
          Connect a model
        </Link>
      </div>
    )
  }
  return (
    <div className="messages welcome">
      <Ship />
      <h3>What do you need?</h3>
      <ul>
        {suggestions.map((text) => (
          <li key={text}>
            <button onClick={() => onPick(text)}>{text}</button>
          </li>
        ))}
      </ul>
    </div>
  )
}

/** Questions that make sense on this page, with these apps. */
function useSuggestions(): string[] {
  const { overview } = useLive()
  const [onApp, params] = useRoute('/apps/:name/:tab?')
  const apps = overview?.apps ?? []
  const broken = apps.filter(({ state }) => state === 'crashed' || state === 'deploy_failed')
  const app = onApp ? apps.find(({ name }) => name === params.name) : undefined
  if (app) {
    const isBroken = broken.includes(app)
    return [
      isBroken ? `What happened to ${app.name}?` : `Is ${app.name} doing well?`,
      `Is there anything strange in the logs of ${app.name}?`,
      app.kind === 'app' ? `Connect ${app.name} to my own domain` : `Which apps use ${app.name}?`,
    ]
  }
  if (apps.length === 0) {
    return [
      'What can you do for me?',
      'Put a project from GitHub online',
      'Create a database',
    ]
  }
  return [
    broken[0] ? `What happened to ${broken[0].name}?` : 'Is everything all right?',
    'What is using the most memory?',
    'Put a project from GitHub online',
  ]
}

function Secret({ onCancel, onSend }: { onCancel: () => void; onSend: () => void }) {
  const [onApp, params] = useRoute('/apps/:name/:tab?')
  return (
    <section className="decide" aria-label="This looks like a secret">
      <h3>Is there a password or a key in this?</h3>
      <p>
        A message goes to the provider of your model. A secret is safer in the variables of the
        app, where it stays on this server.
      </p>
      <div className="row">
        {onApp && (
          <Link href={`/apps/${params.name}/environment`} className="pill hot">
            Open the variables
          </Link>
        )}
        <button className="pill ghost" onClick={onCancel} autoFocus>
          Change the message
        </button>
        <button className="pill ghost" onClick={onSend}>
          Send it anyway
        </button>
      </div>
    </section>
  )
}

interface ComposerProps {
  ref: React.Ref<HTMLTextAreaElement>
  draft: string
  onDraft: (draft: string) => void
  activity: Activity
  sending: boolean
  onSend: () => void
  onStop: () => void
}

function Composer({ ref, draft, onDraft, activity, sending, onSend, onStop }: ComposerProps) {
  const submit = (event: FormEvent) => {
    event.preventDefault()
    onSend()
  }
  const press = (event: KeyboardEvent) => {
    // An open suggestion of a keyboard for other alphabets also uses Enter.
    if (event.key !== 'Enter' || event.shiftKey || event.nativeEvent.isComposing) return
    event.preventDefault()
    if (activity !== 'working') onSend()
  }
  const canStop = activity === 'working' || (activity === 'waiting' && !draft.trim())
  return (
    <form className="composer" onSubmit={submit}>
      <textarea
        ref={ref}
        rows={1}
        value={draft}
        maxLength={8000}
        onChange={(event) => onDraft(event.target.value)}
        onKeyDown={press}
        aria-label="Message"
        placeholder="Ask for anything"
      />
      {canStop ? (
        <button
          key="stop"
          type="button"
          className="pill icon dark"
          onClick={onStop}
          aria-label="Stop"
          title="Stop"
        >
          <StopIcon weight="fill" />
        </button>
      ) : (
        <button
          key="send"
          className="pill icon hot"
          disabled={sending || !draft.trim()}
          aria-label="Send"
          title="Send"
        >
          <ArrowUpIcon weight="bold" />
        </button>
      )}
    </form>
  )
}

interface HistoryProps {
  onOpen: (id: number) => void
  onRemoved: (id: number) => void
}

function History({ onOpen, onRemoved }: HistoryProps): ReactNode {
  const [all, setAll] = useState<Listed[] | null>(null)
  const { busy, error, run } = useAction()
  useEffect(() => {
    run(async () => setAll(await assistant.conversations()))
  }, [run])
  const remove = (id: number) =>
    run(async () => {
      try {
        await assistant.remove(id)
      } catch (err) {
        // Another tab was faster.
        if (!(err instanceof ApiError && err.status === 404)) throw err
      }
      setAll((all) => all?.filter((one) => one.id !== id) ?? null)
      onRemoved(id)
    })
  return (
    <div className="messages" aria-busy={all === null && !error}>
      <ErrorText text={error} />
      {all?.length === 0 && <p className="empty">Your conversations will be here.</p>}
      <ul className="list">
        {all?.map(({ id, title, updated_at, activity }) => (
          <li key={id}>
            <button className="title" onClick={() => onOpen(id)}>
              <strong>{title}</strong>
              <small>
                {activity === 'idle'
                  ? ago(updated_at)
                  : activity === 'waiting'
                    ? 'Waiting for you'
                    : 'In progress'}
              </small>
            </button>
            <Confirm
              label={<TrashIcon weight="bold" />}
              name={`Delete ${title}`}
              className="pill icon"
              question="Delete this conversation? What the assistant did stays."
              yes="Yes, delete it"
              disabled={busy}
              onConfirm={() => remove(id)}
            />
          </li>
        ))}
      </ul>
    </div>
  )
}
