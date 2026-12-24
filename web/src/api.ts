export type State = 'running' | 'deploying' | 'deploy_failed' | 'crashed' | 'stopped'
export type Step = 'queued' | 'downloading' | 'building' | 'starting' | 'checking'

export interface Deploy {
  id: number
  kind: 'deploy' | 'restart' | 'rollback'
  image: string
  /** Null once the image was removed to free space. */
  image_id: string | null
  commit_sha: string | null
  commit_message: string | null
  status: 'active' | 'succeeded' | 'failed' | 'canceled'
  error: string | null
  started_at: number
  finished_at: number | null
}

export interface AppStatus {
  name: string
  image: string
  /** `owner/name` on GitHub, when it is built from code. */
  repo: string | null
  branch: string | null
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

export interface Source {
  repo: string
  branch: string
  installation_id: number | null
  root_dir: string
  dockerfile: string | null
  auto_deploy: boolean
}

export interface Repository {
  name: string
  private: boolean
  branch: string
  installation_id: number
}

export interface GitHubApp {
  name: string
  url: string
}

export interface Domain {
  name: string
  /** Whether it has a certificate, which means that it works. */
  ready: boolean
}

export interface AppDetails {
  settings: AppSettings
  source: Source | null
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
  create: (name: string, memory_mb: number, from: { image: string } | Partial<Source>) =>
    request<void>('POST', '/apps', { name, memory_mb, ...from }),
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
  setSource: (name: string, source: Source) => request<void>('PUT', app(name, '/source'), source),
  cancel: (name: string) => request<void>('POST', app(name, '/cancel')),
  rollBack: (name: string, deploy_id: number) =>
    request<void>('POST', app(name, '/rollback'), { deploy_id }),
  github: () => request<GitHubApp | undefined>('GET', '/github'),
  githubManifest: () => request<{ manifest: string; state: string }>('POST', '/github/manifest'),
  connectGitHub: (code: string, state: string) =>
    request<{ url: string }>('POST', '/github/connect', { code, state }),
  disconnectGitHub: () => request<void>('DELETE', '/github'),
  repositories: () => request<Repository[]>('GET', '/github/repositories'),
  restart: (name: string) => request<void>('POST', app(name, '/restart')),
  start: (name: string) => request<void>('POST', app(name, '/start')),
  stop: (name: string) => request<void>('POST', app(name, '/stop')),
  remove: (name: string) => request<void>('DELETE', app(name)),
  logsUrl: (name: string) => `/api${app(name, '/logs')}`,
  deployLogUrl: (name: string, id: number) => `/api${app(name, `/deploys/${id}/log`)}`,
}
