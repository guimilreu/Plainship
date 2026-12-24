export type State = 'running' | 'deploying' | 'deploy_failed' | 'crashed' | 'stopped'
export type Step = 'downloading' | 'starting' | 'checking'

export interface Deploy {
  id: number
  image: string
  status: 'active' | 'succeeded' | 'failed'
  error: string | null
  started_at: number
  finished_at: number | null
}

export interface AppStatus {
  name: string
  image: string
  memory_mb: number
  state: State
  up: boolean
  reason: string | null
  step: Step | null
  last_crash: { at: number; reason: string } | null
  deploy: Deploy | null
  domains: string[]
  created_at: number
}

export interface Overview {
  docker_error: string | null
  /** Set when domains are not being served. */
  proxy_error: string | null
  apps: AppStatus[]
}

export interface AppSettings {
  memory_mb: number
  cpu_millis: number | null
  port: number | null
  health_path: string | null
}

export interface Domain {
  name: string
  /** Whether it has a certificate, which means that it works. */
  ready: boolean
}

export interface AppDetails {
  settings: AppSettings
  /** The port in use, chosen or found. */
  port: number | null
  domains: Domain[]
  deploys: Deploy[]
}

export interface Variable {
  key: string
  value: string
}

export interface PanelInfo {
  version: string
  domain: Domain | null
}

export interface LogLine {
  at: string
  text: string
  error: boolean
}

export type Session =
  | { status: 'needs_setup' }
  | { status: 'signed_out' }
  | { status: 'signed_in'; email: string }

/** Its message comes from the server and is ready to be shown. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message)
  }
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  let response: Response
  try {
    response = await fetch(`/api${path}`, {
      method,
      headers: body === undefined ? {} : { 'content-type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
  } catch {
    throw new ApiError(0, 'Plainship did not answer. Check your connection and try again.')
  }
  const text = await response.text()
  const data = /^[[{]/.test(text) ? JSON.parse(text) : undefined
  if (!response.ok) {
    if (response.status === 401 && path !== '/sign-in') {
      dispatchEvent(new Event('signed-out'))
    }
    throw new ApiError(response.status, data?.error ?? 'Something went wrong. Try again.')
  }
  return data as T
}

const app = (name: string, action = '') => `/apps/${encodeURIComponent(name)}${action}`

export const api = {
  session: () => request<Session>('GET', '/session'),
  setUp: (token: string, email: string, password: string) =>
    request<void>('POST', '/setup', { token, email, password }),
  signIn: (email: string, password: string) =>
    request<void>('POST', '/sign-in', { email, password }),
  signOut: () => request<void>('POST', '/sign-out'),
  create: (name: string, image: string, memory_mb: number) =>
    request<void>('POST', '/apps', { name, image, memory_mb }),
  show: (name: string) => request<AppDetails>('GET', app(name)),
  configure: (name: string, settings: AppSettings) =>
    request<void>('PUT', app(name, '/settings'), settings),
  env: (name: string) => request<Variable[]>('GET', app(name, '/env')),
  setEnv: (name: string, env: Variable[]) => request<void>('PUT', app(name, '/env'), env),
  addDomain: (name: string, domain: string) =>
    request<void>('POST', app(name, '/domains'), { domain }),
  removeDomain: (name: string, domain: string) =>
    request<void>('DELETE', app(name, `/domains/${encodeURIComponent(domain)}`)),
  panel: () => request<PanelInfo>('GET', '/panel'),
  setPanelDomain: (domain: string | null) => request<void>('PUT', '/panel/domain', { domain }),
  deploy: (name: string, image?: string) => request<void>('POST', app(name, '/deploy'), { image }),
  restart: (name: string) => request<void>('POST', app(name, '/restart')),
  start: (name: string) => request<void>('POST', app(name, '/start')),
  stop: (name: string) => request<void>('POST', app(name, '/stop')),
  remove: (name: string) => request<void>('DELETE', app(name)),
  logsUrl: (name: string) => `/api${app(name, '/logs')}`,
}
