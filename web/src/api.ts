export type State = 'running' | 'high_usage' | 'deploying' | 'deploy_failed' | 'crashed' | 'stopped'
export type Step = 'database' | 'queued' | 'downloading' | 'building' | 'restoring' | 'starting' | 'checking'

/** Databases are apps that Plainship takes care of. */
export type Kind = 'app' | 'postgres' | 'mysql' | 'mariadb' | 'mongodb' | 'redis'

export interface Deploy {
  id: number
  kind: 'deploy' | 'restart' | 'rollback' | 'restore' | 'undo'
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

export interface Usage {
  /** Thousandths of a CPU core. */
  cpu: number
  cpu_limit: number
  /** Bytes. */
  memory: number
  memory_limit: number
  disk: number
  disk_limit: number
  /** Bytes per second. */
  received: number
  sent: number
  read: number
  written: number
}

export interface AppStatus {
  name: string
  kind: Kind
  image: string
  /** `owner/name` on GitHub, when it is built from code. */
  repo: string | null
  branch: string | null
  memory_mb: number
  state: State
  up: boolean
  reason: string | null
  step: Step | null
  usage: Usage | null
  last_crash: { at: number; reason: string } | null
  /** The last one, however it ended. */
  deploy: Deploy | null
  /** The one of the version that runs. */
  current: Deploy | null
  domains: string[]
  /** The folders that outlive its versions. */
  folders: string[]
  backup_problem: string | null
  /** Which of its tasks failed the last time, and why. */
  task_problem: string | null
  /** Which one of the catalog it is, while its first steps are still shown. */
  catalog: string | null
  created_at: number
}

export interface Overview {
  docker_error: string | null
  /** Set when domains are not being served. */
  proxy_error: string | null
  /** Set when the server is running out of something. */
  server_problem: string | null
  /** Set when the disk is almost full. */
  disk_problem: string | null
  usage: Usage | null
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
  /** Where it sends its visitors, when it does not open the app. */
  redirect_to: string | null
}

/** An app of the catalog. */
export interface Offer {
  id: string
  name: string
  category: string
  description: string
  url: string
  image: string
  memory_mb: number
  database: { kind: Kind; memory_mb: number } | null
  questions: { key: string; label: string; hint: string; kind: 'email' }[]
  /** Where to begin, when it is not the first page. */
  open: string | null
  /** The first user, written here or in a variable. */
  login: {
    user: string | null
    user_in: string | null
    password: string | null
    password_in: string | null
  } | null
  after: string[]
  needs_domain: boolean
  /** The variables that have to change together with the domain. */
  address_in: string[]
}

export interface Installation {
  status: 'active' | 'succeeded' | 'failed'
  step: Step | null
  /** What the database is doing, while the app waits for it. */
  database_step: Step | null
  error: string | null
  /** What it printed before it failed. */
  log: string[]
}

export interface AppDetails {
  settings: AppSettings
  source: Source | null
  /** The port in use, chosen or found. */
  port: number | null
  domains: Domain[]
  deploys: Deploy[]
  folders: string[]
  /** Where its image says that it keeps data, and nothing keeps it. */
  lost_folders: string[]
  /** Whether deleting it loses data, also from folders it does not use anymore. */
  has_data: boolean
  has_backups: boolean
  /** The address of a database, with its password. */
  connection: string | null
}

export interface Backup {
  id: number
  scheduled: boolean
  status: Deploy['status']
  /** Null until all of it is in the storage. */
  key: string | null
  size: number | null
  /** What a test found in it, like "12 tables". */
  contents: string | null
  tested_at: number | null
  test_error: string | null
  error: string | null
  started_at: number
  finished_at: number | null
}

export interface OtherBackup {
  key: string
  app: string
  at: string
  size: number
}

export interface Schedule {
  /** 0 means never. */
  every_hours: number
  /** Minutes after midnight, in UTC. */
  at_minute: number
  keep: number
  pause: boolean
}

export interface AppBackups {
  /** Whether there is a place for them. */
  ready: boolean
  schedule: Schedule
  records: Backup[]
  /** What it used before each restore, for a few days. `at` is when that ended. */
  replaced: { at: number; until: number }[]
}

export interface Destination {
  endpoint: string
  region: string
  bucket: string
  folder: string
  access_key: string
  /** Never comes from the server. Null keeps the saved one. */
  secret_key: string | null
}

export interface FileEntry {
  name: string
  /** Ready to be part of an address, because a name can be anything. */
  path: string
  kind: 'folder' | 'file' | 'link' | 'other'
  size: number
  modified_at: number
}

export interface TaskPlan {
  name: string
  command: string
  /** The five fields of cron, in UTC. */
  cron: string
  /** How long a run can take. */
  minutes: number
  paused: boolean
}

export interface TaskRun {
  id: number
  scheduled: boolean
  status: 'active' | 'succeeded' | 'failed' | 'canceled' | 'skipped'
  /** How many times in a row it was skipped for the same reason. */
  times: number
  exit_code: number | null
  output: string
  truncated: boolean
  error: string | null
  started_at: number
  finished_at: number | null
}

export interface Task extends TaskPlan {
  id: number
  next_at: number
  last: TaskRun | null
}

/** An app on its way back from the backup of another server. */
export interface Return {
  name: string
  kind: Kind
  status: 'waiting' | 'active' | 'succeeded' | 'failed'
  has_data: boolean
  backup_at: number | null
  error: string | null
}

/** What a backup of a panel would bring back. */
export interface PanelPreview {
  key: string
  at: number
  version: string
  email: string | null
  apps: { name: string; kind: Kind; has_data: boolean; backup_at: number | null }[]
  copies: { key: string; at: string }[]
}

export interface PanelBackupStatus {
  enabled: boolean
  /** Whether there is a storage for it. */
  ready: boolean
  last: { at: number; error: string | null; good_at: number | null; size: number | null } | null
}

export interface Release {
  version: string
  notes: string
  at: string
}

export interface UpgradeStatus {
  version: string
  /** Whether the panel can install another version. */
  managed: boolean
  check: boolean
  checked_at: number | null
  error: string | null
  releases: Release[]
  previous: string | null
  report: {
    state: 'active' | 'succeeded' | 'failed'
    reverts: boolean
    version: string
    error: string | null
    at: number
  } | null
}

/** All of it in bytes. */
export interface DiskReport {
  total: number
  free: number
  parts: {
    apps: number
    old_versions: number
    builds: number
    data: number
    panel: number
    other_docker: number
    everything_else: number
  }
  /** What can go. `versions` is how many. */
  spare: { old_versions: number; versions: number; builds: number }
}

export interface Variable {
  key: string
  value: string
}

export interface PanelInfo {
  version: string
  domain: Domain | null
}

/** When an app changed state. */
export interface StateEvent {
  at: number
  state: State
  up: boolean
  reason: string | null
}

export interface Trouble extends StateEvent {
  app: string
}

export interface Mail {
  to: string
  from: string
  host: string
  port: number
  user: string
  /** Never comes from the server. Null keeps the saved one. */
  password: string | null
}

export interface Alerts {
  email: Mail | null
  webhook: string | null
  rules: { crashes: boolean; deploys: boolean; usage: boolean; backups: boolean; tasks: boolean }
  thresholds: { cpu: number; memory: number; disk: number }
}

export interface Retention {
  days: number
  megabytes: number
}

export interface LogLine {
  /** Only lines from an app have one. */
  id?: number
  /** Milliseconds since the Unix epoch. */
  at: number
  text: string
  error: boolean
}

export type Who = 'person' | 'assistant' | 'mcp' | 'plainship' | 'visitor'

export interface ActivityEntry {
  id: number
  at: number
  who: Who
  /** Null when it did not come through the network. */
  address: string | null
  app: string | null
  text: string
  worked: boolean
  times: number
}

export interface TwoFactor {
  enabled: boolean
  /** How many are left. */
  recovery_codes: number
}

export interface TwoFactorKey {
  secret: string
  account: string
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

export async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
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

function params(values: Record<string, string | number | undefined>) {
  const set = Object.entries(values).filter(([, value]) => value !== undefined && value !== '')
  return new URLSearchParams(set.map(([key, value]) => [key, String(value)]))
}

const app = (name: string, action = '') => `/apps/${encodeURIComponent(name)}${action}`

export const api = {
  session: () => request<Session>('GET', '/session'),
  setUp: (token: string, email: string, password: string) =>
    request<void>('POST', '/setup', { token, email, password }),
  /** Answers when a code has to come too, and signs in otherwise. */
  signIn: (email: string, password: string, code?: string) =>
    request<{ status: 'needs_code' } | undefined>('POST', '/sign-in', { email, password, code }),
  twoFactor: () => request<TwoFactor>('GET', '/two-factor'),
  startTwoFactor: (password: string) => request<TwoFactorKey>('POST', '/two-factor', { password }),
  confirmTwoFactor: (code: string) =>
    request<{ recovery_codes: string[] }>('POST', '/two-factor/confirm', { code }),
  renewRecoveryCodes: (password: string) =>
    request<{ recovery_codes: string[] }>('POST', '/two-factor/codes', { password }),
  turnOffTwoFactor: (password: string) => request<void>('POST', '/two-factor/off', { password }),
  activity: (filter: { before?: number; who?: string; app?: string }) =>
    request<ActivityEntry[]>('GET', `/activity?${params(filter)}`),
  changePassword: (current: string, password: string) =>
    request<void>('PUT', '/password', { current, new: password }),
  signOut: () => request<void>('POST', '/sign-out'),
  create: (
    name: string,
    memory_mb: number,
    from: { image: string } | { database: Kind; version: string } | Partial<Source>,
  ) =>
    request<void>('POST', '/apps', { name, memory_mb, ...from }),
  show: (name: string) => request<AppDetails>('GET', app(name)),
  configure: (name: string, settings: AppSettings) =>
    request<void>('PUT', app(name, '/settings'), settings),
  env: (name: string) => request<Variable[]>('GET', app(name, '/env')),
  setEnv: (name: string, env: Variable[]) => request<void>('PUT', app(name, '/env'), env),
  setFolders: (name: string, paths: string[]) =>
    request<void>('PUT', app(name, '/folders'), paths),
  backups: (name: string) => request<AppBackups>('GET', app(name, '/backups')),
  backUp: (name: string) => request<void>('POST', app(name, '/backups')),
  cancelBackup: (name: string) => request<void>('POST', app(name, '/backups/cancel')),
  setSchedule: (name: string, schedule: Schedule) =>
    request<void>('PUT', app(name, '/backups'), schedule),
  otherBackups: (name: string) => request<OtherBackup[]>('GET', app(name, '/backups/others')),
  restore: (name: string, key: string) => request<void>('POST', app(name, '/restore'), { key }),
  undoRestore: (name: string, at: number) =>
    request<void>('POST', app(name, '/restore/undo'), { at }),
  destination: () => request<Destination | undefined>('GET', '/backups'),
  setDestination: (destination: Destination) => request<void>('PUT', '/backups', destination),
  forgetDestination: () => request<void>('DELETE', '/backups'),
  lookForPanel: (token: string, destination: Destination, code: string, key?: string) =>
    request<PanelPreview>('POST', '/recovery/look', { token, destination, code, key }),
  bringPanelBack: (token: string, destination: Destination, code: string, key: string) =>
    request<void>('POST', '/recovery/start', { token, destination, code, key }),
  returns: () => request<Return[]>('GET', '/recovery'),
  retryReturn: (name: string, empty: boolean) =>
    request<void>('POST', `/recovery/apps/${encodeURIComponent(name)}`, { empty }),
  dismissReturns: () => request<void>('DELETE', '/recovery'),
  panelBackup: () => request<PanelBackupStatus>('GET', '/panel/backup'),
  setPanelBackup: (enabled: boolean) =>
    request<{ code: string | null }>('PUT', '/panel/backup', { enabled }),
  backUpPanel: () => request<void>('POST', '/panel/backup/run'),
  upgrades: () => request<UpgradeStatus>('GET', '/upgrade'),
  setUpgradeCheck: (check: boolean) => request<void>('PUT', '/upgrade', { check }),
  upgrade: (wish: { version: string } | { revert: true }) =>
    request<void>('POST', '/upgrade', wish),
  disk: () => request<DiskReport>('GET', '/disk'),
  cleanDisk: () =>
    request<{ freed: number; skipped: string[]; report: DiskReport }>('POST', '/disk/clean'),
  addDomain: (name: string, domain: string, redirect_to: string | null = null) =>
    request<void>('POST', app(name, '/domains'), { domain, redirect_to }),
  redirectDomain: (name: string, domain: string, redirect_to: string | null) =>
    request<void>('PUT', app(name, `/domains/${encodeURIComponent(domain)}`), { redirect_to }),
  removeDomain: (name: string, domain: string) =>
    request<void>('DELETE', app(name, `/domains/${encodeURIComponent(domain)}`)),
  catalog: () => request<Offer[]>('GET', '/catalog'),
  install: (id: string, name: string, domain: string, values: Record<string, string>) =>
    request<void>('POST', `/catalog/${encodeURIComponent(id)}`, { name, domain, values }),
  installation: (name: string) =>
    request<Installation>('GET', `/catalog/installs/${encodeURIComponent(name)}`),
  dismissSteps: (name: string) => request<void>('DELETE', app(name, '/steps')),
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
  /** Does again what the last deploy could not do. */
  retry: (name: string) => request<void>('POST', app(name, '/retry')),
  restart: (name: string) => request<void>('POST', app(name, '/restart')),
  start: (name: string) => request<void>('POST', app(name, '/start')),
  stop: (name: string) => request<void>('POST', app(name, '/stop')),
  remove: (name: string) => request<void>('DELETE', app(name)),
  logs: (name: string, search: { query?: string; before?: number; until?: number }) =>
    request<{ lines: Required<LogLine>[]; newest: number }>('GET', app(name, `/logs?${params(search)}`)),
  liveLogsUrl: (name: string, after: number) => `/api${app(name, `/logs/live?after=${after}`)}`,
  usage: (name: string | null, from: number, to: number, points: number) => {
    const path = `/usage?${params({ from, to, points })}`
    return request<(Usage | null)[]>('GET', name === null ? path : app(name, path))
  },
  history: (name: string, until: number | null) =>
    request<StateEvent[]>('GET', app(name, `/history?${params({ until: until ?? undefined })}`)),
  troubles: (from: number, to: number) =>
    request<Trouble[]>('GET', `/troubles?${params({ from, to })}`),
  past: (at: number) => request<Overview>('GET', `/past?${params({ at })}`),
  alerts: () => request<Alerts & { failure: string | null }>('GET', '/alerts'),
  setAlerts: (alerts: Alerts) => request<void>('PUT', '/alerts', alerts),
  testAlerts: () => request<void>('POST', '/alerts/test'),
  retention: () => request<Retention & { size: number }>('GET', '/retention'),
  setRetention: (retention: Retention) => request<void>('PUT', '/retention', retention),
  openTerminal: (name: string, columns: number, rows: number) =>
    request<{ id: string }>('POST', app(name, '/terminals'), { columns, rows }),
  terminalUrl: (name: string, id: string) => `/api${app(name, `/terminals/${id}`)}`,
  typeInTerminal: (name: string, id: string, number: number, text: string) =>
    request<void>('POST', app(name, `/terminals/${id}/input`), { number, text }),
  resizeTerminal: (name: string, id: string, columns: number, rows: number) =>
    request<void>('PUT', app(name, `/terminals/${id}/size`), { columns, rows }),
  /** The folders themselves without a path. */
  files: (name: string, path: string | null) =>
    request<{ entries: FileEntry[]; truncated: boolean }>(
      'GET',
      app(name, path === null ? '/files' : `/files?path=${path}`),
    ),
  fileText: (name: string, path: string) =>
    request<{ text: string | null; size: number; truncated: boolean }>(
      'GET',
      app(name, `/files/text?path=${path}`),
    ),
  downloadUrl: (name: string, path: string) =>
    `/api${app(name, `/files/download?path=${path}`)}`,
  tasks: (name: string) => request<Task[]>('GET', app(name, '/tasks')),
  createTask: (name: string, plan: TaskPlan) => request<Task>('POST', app(name, '/tasks'), plan),
  changeTask: (name: string, id: number, plan: TaskPlan) =>
    request<void>('PUT', app(name, `/tasks/${id}`), plan),
  removeTask: (name: string, id: number) => request<void>('DELETE', app(name, `/tasks/${id}`)),
  runTask: (name: string, id: number) => request<void>('POST', app(name, `/tasks/${id}/run`)),
  cancelTask: (name: string, id: number) => request<void>('POST', app(name, `/tasks/${id}/cancel`)),
  taskRuns: (name: string, id: number) =>
    request<TaskRun[]>('GET', app(name, `/tasks/${id}/runs`)),
  /** The next times of a schedule. */
  upcoming: (cron: string) => request<number[]>('GET', `/upcoming?${params({ cron })}`),
  deployLogUrl: (name: string, id: number) => `/api${app(name, `/deploys/${id}/log`)}`,
}
