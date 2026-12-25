import { CheckIcon, CopyIcon } from '@phosphor-icons/react'
import { type FormEvent, useCallback, useEffect, useRef, useState } from 'react'
import { Confirm, ErrorText, Field, verbatim } from '../form'
import { useAction } from '../hooks'
import { ago } from '../status'
import {
  type AssistantSettings as Settings,
  type Connection,
  type Model,
  type Price,
  type Token,
  assistant,
} from './api'

const dollars = (amount: number) =>
  `$${amount.toLocaleString('en', { minimumFractionDigits: 2, maximumFractionDigits: amount < 1 ? 3 : 2 })}`

export function AssistantSettings() {
  const [settings, setSettings] = useState<Settings | null>(null)
  const { error, run } = useAction()
  const load = useCallback(() => run(async () => setSettings(await assistant.settings())), [run])
  useEffect(() => {
    load()
  }, [load])
  const card = useRef<HTMLElement>(null)
  useEffect(() => {
    if (settings && location.hash === '#assistant') card.current?.scrollIntoView()
  }, [settings])
  return (
    <section className="card" id="assistant" ref={card}>
      <h2>Assistant</h2>
      <p>
        Does everything in this panel for you, in a conversation. It needs a model from a provider,
        who charges you for what it uses. What it reads, like logs, goes to that provider. The
        values of variables, passwords, and keys do not.
      </p>
      {settings ? (
        <Connect
          key={JSON.stringify(settings.connection)}
          settings={settings}
          onSaved={async () => {
            await load()
            dispatchEvent(new Event('assistant-changed'))
          }}
        />
      ) : (
        error && (
          <>
            <ErrorText text={error} />
            <button className="pill" onClick={load}>
              Try again
            </button>
          </>
        )
      )}
    </section>
  )
}

function Connect({ settings, onSaved }: { settings: Settings; onSaved: () => Promise<void> }) {
  const saved = settings.connection
  const [provider, setProvider] = useState(saved?.provider ?? settings.providers[0]!.id)
  const [address, setAddress] = useState(saved?.address ?? '')
  const [key, setKey] = useState('')
  const [models, setModels] = useState<Model[] | null>(null)
  const [model, setModel] = useState(saved?.model ?? '')
  const [prices, setPrices] = useState({
    input: saved?.own_price ? String(saved.price?.input ?? '') : '',
    output: saved?.own_price ? String(saved.price?.output ?? '') : '',
  })
  const [limit, setLimit] = useState(saved?.limit ? String(saved.limit) : '')
  const { busy, error, run, forget } = useAction()
  const about = settings.providers.find(({ id }) => id === provider)!
  const isOther = provider === 'other'
  const isSavedPlace = saved?.provider === provider && (saved.address ?? '') === address
  const hasKey = isSavedPlace && saved.has_key

  const startOver = () => {
    setModels(null)
    setModel(isSavedPlace ? saved.model : '')
    forget()
  }
  const chosen = models?.find(({ id }) => id === model)
  const isSavedModel = isSavedPlace && saved.model === model
  // Of a model that the provider listed, only the provider knows the price.
  const known = chosen ? chosen.price : isSavedModel && !saved.own_price ? saved.price : null
  const typed: Price | null =
    prices.input && prices.output
      ? { input: Number(prices.input), cached: Number(prices.input), output: Number(prices.output) }
      : null
  const connection: Connection = {
    provider,
    address: isOther ? address.trim() : null,
    key: key.trim() || null,
    model,
    limit: limit ? Number(limit) : null,
    price: known ?? typed,
  }

  const showModels = () =>
    run(async () => {
      const found = await assistant.models(connection)
      setModels(found)
      if (!found.some(({ id }) => id === model)) {
        setModel(found.find(({ suggested }) => suggested)?.id ?? '')
      }
    })
  const save = (event: FormEvent) => {
    event.preventDefault()
    if (!model) return void showModels()
    run(async () => {
      await assistant.save(connection)
      setKey('')
      await onSaved()
    })
  }
  const canAsk = isOther ? address.trim() !== '' : key.trim() !== '' || hasKey

  return (
    <form className="connect" onSubmit={save}>
      <div className="fields">
        <div className="field">
          <label htmlFor="assistant-provider">Provider</label>
          <select
            id="assistant-provider"
            value={provider}
            onChange={(event) => {
              setProvider(event.target.value)
              setAddress('')
              setKey('')
              setModels(null)
              setModel(event.target.value === saved?.provider ? saved.model : '')
              if (event.target.value === saved?.provider) setAddress(saved.address ?? '')
              forget()
            }}
          >
            {settings.providers.map(({ id, name }) => (
              <option key={id} value={id}>
                {id === 'other' ? 'Other, compatible with OpenAI' : name}
              </option>
            ))}
          </select>
        </div>
        {isOther && (
          <Field
            label="Address"
            hint="Over HTTPS, or in the local network."
            type="url"
            value={address}
            onChange={(event) => {
              setAddress(event.target.value)
              setModels(null)
            }}
            placeholder="http://192.168.1.5:11434/v1"
            required
            {...verbatim}
          />
        )}
        <div className="field">
          <label htmlFor="assistant-key">Key</label>
          <input
            id="assistant-key"
            type="password"
            value={key}
            onChange={(event) => {
              setKey(event.target.value)
              startOver()
            }}
            placeholder={hasKey ? 'Saved' : isOther ? 'Only if it needs one' : ''}
            required={!isOther && !hasKey}
            autoComplete="new-password"
            aria-describedby={about.keys ? 'assistant-key-hint' : undefined}
          />
          {about.keys && (
            <small id="assistant-key-hint">
              <a className="link" href={about.keys} target="_blank" rel="noreferrer">
                Get one from {about.name}
              </a>
            </small>
          )}
        </div>
        <ModelField models={models} model={model} canType={isOther} onModel={setModel} />
        <Field
          label="Limit for a month, in dollars"
          hint="The assistant stops when it gets there. Leave it empty for no limit."
          type="number"
          min={0.01}
          max={100000}
          step="any"
          inputMode="decimal"
          value={limit}
          onChange={(event) => setLimit(event.target.value)}
          placeholder="10"
        />
      </div>
      {model &&
        (known ? (
          <p>
            {known.input === 0 && known.output === 0
              ? 'This model is free.'
              : `A million tokens cost ${dollars(known.input)} to read and ${dollars(known.output)} to write.`}{' '}
            {!chosen || provider !== 'openrouter'
              ? `Checked on ${settings.prices_checked}, so look at the provider for what is true now.`
              : 'This is what OpenRouter says now.'}
          </p>
        ) : (
          <div className="hint">
            <p>
              Plainship does not know what this model costs. Type it to see your spending, or to use
              a limit.
            </p>
            <div className="fields">
              <Field
                label="Dollars for a million tokens it reads"
                type="number"
                min={0}
                step="any"
                inputMode="decimal"
                required={limit !== ''}
                value={prices.input}
                onChange={(event) => setPrices({ ...prices, input: event.target.value })}
              />
              <Field
                label="Dollars for a million tokens it writes"
                type="number"
                min={0}
                step="any"
                inputMode="decimal"
                required={limit !== ''}
                value={prices.output}
                onChange={(event) => setPrices({ ...prices, output: event.target.value })}
              />
            </div>
          </div>
        ))}
      <ErrorText text={error} />
      <div className="save">
        {model ? (
          <button className="pill dark" disabled={busy}>
            Save
          </button>
        ) : null}
        {!models && (
          <button
            type="button"
            className={model ? 'pill' : 'pill dark'}
            disabled={busy || !canAsk}
            onClick={showModels}
          >
            {model ? 'Show other models' : 'Choose a model'}
          </button>
        )}
        {saved && (
          <Confirm
            label="Disconnect"
            question="Disconnect the assistant? Its key is deleted. Your conversations stay."
            yes="Yes, disconnect it"
            disabled={busy}
            onConfirm={() =>
              run(async () => {
                await assistant.forget()
                await onSaved()
              })
            }
          />
        )}
        <small role="status">{busy ? 'One moment.' : <Spent settings={settings} />}</small>
      </div>
    </form>
  )
}

interface ModelFieldProps {
  models: Model[] | null
  model: string
  /** Not every server has a list. */
  canType: boolean
  onModel: (model: string) => void
}

function ModelField({ models, model, canType, onModel }: ModelFieldProps) {
  if (!models) {
    if (canType) {
      return (
        <Field
          label="Model"
          hint="Type its name, or choose it from the list of the server."
          value={model}
          onChange={(event) => onModel(event.target.value)}
          {...verbatim}
        />
      )
    }
    return model && <Field label="Model" value={model} readOnly />
  }
  const options = (suggested: boolean) =>
    models
      .filter((model) => model.suggested === suggested)
      .map(({ id, name }) => (
        <option key={id} value={id}>
          {name}
        </option>
      ))
  const isSuggested = models.some(({ id, suggested }) => suggested && id === model)
  return (
    <div className="field">
      <label htmlFor="assistant-model">Model</label>
      <select
        id="assistant-model"
        value={model}
        onChange={(event) => onModel(event.target.value)}
        aria-describedby="assistant-model-hint"
        required
      >
        <option value="" disabled>
          Choose one
        </option>
        {models.some(({ suggested }) => suggested) ? (
          <>
            <optgroup label="A good choice for this">{options(true)}</optgroup>
            <optgroup label="All the others">{options(false)}</optgroup>
          </>
        ) : (
          options(false)
        )}
      </select>
      <small id="assistant-model-hint">
        {isSuggested
          ? 'Its provider recommends it for work like this. We did not test it.'
          : 'It has to be able to use tools.'}
      </small>
    </div>
  )
}

function Spent({ settings: { month } }: { settings: Settings }) {
  const tokens = month.input_tokens + month.output_tokens
  if (tokens === 0) return null
  const amount = tokens.toLocaleString('en', { notation: 'compact' })
  const unknown = month.unpriced > 0 && ' The cost of some of it is unknown.'
  return (
    <>
      This month: {dollars(month.cost)} for {amount} tokens.{unknown}
    </>
  )
}

/** Lets other assistants use the panel, through MCP. */
export function Access() {
  const [tokens, setTokens] = useState<Token[] | null>(null)
  const [created, setCreated] = useState<string | null>(null)
  const [name, setName] = useState('')
  const { busy, error, run } = useAction()
  const load = useCallback(async () => setTokens(await assistant.tokens()), [])
  useEffect(() => {
    run(load)
  }, [run, load])

  const create = (event: FormEvent) => {
    event.preventDefault()
    run(async () => {
      const { token } = await assistant.createToken(name)
      setCreated(token)
      setName('')
      await load()
    })
  }
  const remove = (id: number) =>
    run(async () => {
      await assistant.removeToken(id)
      setCreated(null)
      await load()
    })

  return (
    <section className="card">
      <h2>Access for other assistants</h2>
      <p>
        Claude, and other programs that speak MCP, can use this panel too. Each one gets a token.
        What cannot be taken back still waits here until you confirm it.
      </p>
      {tokens && tokens.length > 0 && (
        <ul className="copies">
          {tokens.map(({ id, name, last_used_at }) => (
            <li key={id}>
              <div>
                <strong>{name}</strong>
                <small>{last_used_at ? `Used ${ago(last_used_at)}` : 'Never used'}</small>
              </div>
              <Confirm
                label="Remove"
                name={`Remove ${name}`}
                question={`Remove the access of ${name}? It stops working right away.`}
                yes="Yes, remove it"
                disabled={busy}
                onConfirm={() => remove(id)}
              />
            </li>
          ))}
        </ul>
      )}
      {created ? (
        <HowToConnect token={created} onDone={() => setCreated(null)} />
      ) : (
        <form className="connect" onSubmit={create}>
          <Field
            label="Name"
            hint="To know later what uses it."
            value={name}
            onChange={(event) => setName(event.target.value)}
            placeholder="Claude on my laptop"
            maxLength={60}
            required
          />
          <ErrorText text={error} />
          <button className="pill dark" disabled={busy || !name.trim()}>
            Create a token
          </button>
        </form>
      )}
      {created && <ErrorText text={error} />}
    </section>
  )
}

function HowToConnect({ token, onDone }: { token: string; onDone: () => void }) {
  const address = `${location.origin}/mcp`
  const command = `claude mcp add --transport http plainship ${address} --header "Authorization: Bearer ${token}"`
  const server = {
    type: 'http',
    url: address,
    headers: { Authorization: `Bearer ${token}` },
  }
  const file = JSON.stringify({ mcpServers: { plainship: server } })
  const isLocal = ['localhost', '127.0.0.1', '[::1]'].includes(location.hostname)
  return (
    <div className="connect">
      <p>Copy what you need now. The token is not shown again.</p>
      <Copied label="Token" value={token} />
      <Copied label="Claude Code, in a terminal" value={command} />
      <Copied label="Programs with a file of MCP servers" value={file} />
      <Copied label="Address, for all the others" value={address} />
      {isLocal && (
        <p>
          This address only works on this computer. Give the panel a domain to reach it from
          others.
        </p>
      )}
      <button className="pill dark" onClick={onDone}>
        I have it
      </button>
    </div>
  )
}

function Copied({ label, value }: { label: string; value: string }) {
  const [copied, setCopied] = useState(false)
  const field = useRef<HTMLInputElement>(null)
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      setTimeout(() => setCopied(false), 2000)
    } catch {
      // Without HTTPS a browser has no clipboard, so the person copies it.
      field.current?.select()
    }
  }
  return (
    <div className="field copied">
      <label>
        {label}
        <input ref={field} className="code" value={value} readOnly />
      </label>
      <button
        type="button"
        className="pill icon"
        onClick={copy}
        aria-label={copied ? 'Copied' : `Copy: ${label}`}
        title="Copy"
      >
        {copied ? <CheckIcon weight="bold" /> : <CopyIcon weight="bold" />}
      </button>
    </div>
  )
}
