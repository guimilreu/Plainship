import {
  CheckIcon,
  CubeIcon,
  DatabaseIcon,
  GithubLogoIcon,
  GlobeSimpleIcon,
  HourglassIcon,
  LightningIcon,
  ProhibitIcon,
  StackIcon,
  WarningIcon,
  XIcon,
} from '@phosphor-icons/react'
import type { ReactNode } from 'react'
import type { AppStatus, Deploy, State, Step } from './api'
import { DATABASES } from './databases'
import type { Pose } from './panel'

const STATES: Record<State, { label: string; color: string; pose: Pose }> = {
  running: { label: 'Running', color: 'var(--run)', pose: 'flying' },
  high_usage: { label: 'High usage', color: 'var(--warn)', pose: 'flying' },
  deploying: { label: 'Deploying', color: 'var(--go)', pose: 'warming' },
  deploy_failed: { label: 'Deploy failed', color: 'var(--bad)', pose: 'flying' },
  crashed: { label: 'Crashed', color: 'var(--bad)', pose: 'crashed' },
  stopped: { label: 'Stopped', color: 'var(--off)', pose: 'parked' },
}

export const STEPS: Record<Step, string> = {
  database: 'Starting its database',
  queued: 'Waiting for another build to finish',
  downloading: 'Downloading it',
  building: 'Building it',
  restoring: 'Loading the backup into a new place',
  starting: 'Starting it',
  checking: 'Checking that it stays up',
}

/** Someone should look at it. */
export const needsAttention = ({ state, backup_problem, task_problem }: AppStatus) =>
  state === 'crashed' ||
  state === 'deploy_failed' ||
  state === 'high_usage' ||
  backup_problem !== null ||
  task_problem !== null

/** Its first version never worked, so there is nothing running. */
export const neverLaunched = (app: AppStatus) => app.state === 'deploy_failed' && !app.up

export const poseOf = (app: AppStatus): Pose =>
  neverLaunched(app) ? 'crashed' : STATES[app.state].pose

/** `shop crashed`, as a title. */
export function headline(app: AppStatus): string {
  if (neverLaunched(app)) return `${app.name} did not launch`
  if (app.state === 'running' && app.backup_problem) return `${app.name} has no good backup`
  if (app.state === 'running' && app.task_problem) return `A task of ${app.name} failed`
  if (app.state === 'deploying' && app.deploy?.kind === 'restore') return `Restoring ${app.name}`
  return {
    running: `${app.name} is running`,
    high_usage: `${app.name} is close to its limit`,
    deploying: `Deploying ${app.name}`,
    deploy_failed: `${app.name} was not updated`,
    crashed: `${app.name} crashed`,
    stopped: `${app.name} is stopped`,
  }[app.state]
}

export function StateLabel({ state }: { state: State }) {
  const { label, color } = STATES[state]
  return (
    <span className={state === 'deploying' ? 'state busy' : 'state'}>
      <i style={{ background: color }} />
      {label}
    </span>
  )
}

/** How a deploy or a backup ended. */
export const MARKS: Record<Deploy['status'] | 'untrusted', ReactNode> = {
  active: <HourglassIcon weight="bold" />,
  succeeded: <CheckIcon weight="bold" />,
  untrusted: <WarningIcon weight="bold" />,
  failed: <XIcon weight="bold" />,
  canceled: <ProhibitIcon weight="bold" />,
}

const ICONS = [
  { match: /postgres|mysql|maria|mongo/, icon: DatabaseIcon },
  { match: /redis|valkey|memcached/, icon: StackIcon },
  { match: /nginx|caddy|httpd|traefik/, icon: GlobeSimpleIcon },
  { match: /worker|queue|job/, icon: LightningIcon },
]
const COLORS = ['#e5484d', '#3b6fe0', '#b45309', '#7c4fe0', '#0f8a7e', '#5b6b84', '#2f6690', '#c2447a']

/** The same name always gets the same color. */
export const colorOf = (name: string) => {
  const sum = [...name].reduce((total, letter) => total * 31 + letter.charCodeAt(0), 7)
  return COLORS[sum % COLORS.length]
}

export function AppIcon({ app }: { app: Pick<AppStatus, 'name' | 'image' | 'repo'> }) {
  const about = app.repo ? app.name : `${app.name} ${app.image}`
  const Icon =
    ICONS.find(({ match }) => match.test(about))?.icon ?? (app.repo ? GithubLogoIcon : CubeIcon)
  return (
    <span className="app-icon" style={{ background: colorOf(app.name) }}>
      <Icon weight="fill" />
    </span>
  )
}

export const memory = (mb: number) => (mb >= 1024 ? `${+(mb / 1024).toFixed(1)} GB` : `${mb} MB`)

/** `nginx:latest` says nothing more than `nginx`. */
export const shortImage = (image: string) =>
  image.replace(/:latest$/, '').replace(/@sha256:(.{12}).*$/, '@$1')

/** `PostgreSQL 18`, or the image of an app. */
export function about({ kind, image }: AppStatus): string {
  if (kind === 'app') return shortImage(image)
  const version = /:([\d.]+)/.exec(image)?.[1] ?? ''
  return `${DATABASES[kind].label} ${version}`
}

/** What runs now, or would run if it was started. */
export const running = (app: AppStatus) =>
  app.repo && app.current ? versionOf(app.current) : about(app)

/** What a version is, for a person: its commit, or its image. */
export const versionOf = (deploy: Deploy) =>
  deploy.commit_sha
    ? deploy.commit_message || `Commit ${deploy.commit_sha.slice(0, 7)}`
    : shortImage(deploy.image) || 'The last commit'

export function ago(seconds: number): string {
  const elapsed = Math.max(0, Date.now() / 1000 - seconds)
  const format = new Intl.RelativeTimeFormat('en', { numeric: 'auto' })
  if (elapsed < 60) return 'just now'
  if (elapsed < 3600) return format.format(-Math.floor(elapsed / 60), 'minute')
  if (elapsed < 86400) return format.format(-Math.floor(elapsed / 3600), 'hour')
  return format.format(-Math.floor(elapsed / 86400), 'day')
}
