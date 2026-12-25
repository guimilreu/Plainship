import { request } from '../api'

export interface Price {
  /** Dollars for a million tokens. */
  input: number
  cached: number
  output: number
}

export interface Connection {
  provider: string
  address: string | null
  /** Null keeps the saved one. It never comes back from the server. */
  key: string | null
  model: string
  limit: number | null
  price: Price | null
}

export interface AssistantSettings {
  providers: { id: string; name: string; keys: string }[]
  connection:
    | (Omit<Connection, 'key'> & {
        has_key: boolean
        /** Whether the price is not known, and the person can type it. */
        own_price: boolean
      })
    | null
  prices_checked: string
  month: { input_tokens: number; output_tokens: number; cost: number; unpriced: number }
}

export interface Model {
  id: string
  name: string
  price: Price | null
  suggested: boolean
}

export type Activity = 'idle' | 'working' | 'waiting'

export interface Request {
  id: number
  warning: string
  details: [name: string, value: string][]
  expires_at: number
}

export type Item =
  | { id: number; kind: 'user' | 'text' | 'note'; text: string }
  | {
      id: number
      kind: 'tool'
      title: string
      level: 'read' | 'change' | 'confirm'
      state: 'running' | 'waiting' | 'done' | 'failed' | 'refused' | 'stopped'
      output: string
      approval: Request | null
    }

export interface Conversation {
  title: string
  activity: Activity
  items: Item[]
  /** What the model is writing now. */
  words: string
}

export interface Listed {
  id: number
  title: string
  updated_at: number
  activity: Activity
}

export interface Approval extends Request {
  title: string
  conversation_id: number | null
  /** The program that asks, when it is not the assistant. */
  program: string | null
}

export interface Token {
  id: number
  name: string
  created_at: number
  last_used_at: number | null
}

export interface Said {
  text: string
  page: string
  clock: string
  /** Send it even though it looks like it has a secret in it. */
  anyway: boolean
}

type Sent = { id: number } | { looks_secret: true }

const conversation = (id: number, action = '') => `/assistant/conversations/${id}${action}`

export const assistant = {
  settings: () => request<AssistantSettings>('GET', '/assistant'),
  save: (connection: Connection) => request<void>('PUT', '/assistant', connection),
  forget: () => request<void>('DELETE', '/assistant'),
  models: (connection: Connection) => request<Model[]>('POST', '/assistant/models', connection),
  conversations: () => request<Listed[]>('GET', '/assistant/conversations'),
  start: (said: Said) => request<Sent>('POST', '/assistant/conversations', said),
  say: (id: number, said: Said) => request<Sent>('POST', conversation(id, '/messages'), said),
  stop: (id: number) => request<void>('POST', conversation(id, '/stop')),
  remove: (id: number) => request<void>('DELETE', conversation(id)),
  liveUrl: (id: number) => `/api${conversation(id, '/live')}`,
  approvals: () => request<Approval[]>('GET', '/assistant/approvals'),
  confirm: (id: number) =>
    request<{ ok: boolean; text: string }>('POST', `/assistant/approvals/${id}/confirm`),
  cancel: (id: number) => request<void>('POST', `/assistant/approvals/${id}/cancel`),
  tokens: () => request<Token[]>('GET', '/assistant/tokens'),
  createToken: (name: string) => request<{ token: string }>('POST', '/assistant/tokens', { name }),
  removeToken: (id: number) => request<void>('DELETE', `/assistant/tokens/${id}`),
}
