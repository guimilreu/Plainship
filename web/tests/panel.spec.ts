import { type ChildProcess, execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'
import { AxeBuilder } from '@axe-core/playwright'
import { type Page, expect, test } from '@playwright/test'
import { parseEnv } from '../src/env'
import { type FakeGitHub, startGitHub } from './github'
import { startModel } from './model'

const IMAGE = 'nginx:1.29-alpine'
const NAME = `web-${process.pid}`
const STORAGE = `plainship-${NAME}-storage`
const STORAGE_IMAGE = 'rustfs/rustfs:1.0.7'
const STORAGE_KEYS = [
  '--env=RUSTFS_ACCESS_KEY=plainship-test',
  '--env=RUSTFS_SECRET_KEY=only-for-this-test',
]
const data = mkdtempSync(join(tmpdir(), 'plainship-'))
const PANEL = 'http://127.0.0.1:4611'
let github: FakeGitHub
let server: ChildProcess
let setupUrl: string

test.beforeAll(async () => {
  const ports = ['--addr', '127.0.0.1:4611', '--http-port', '4612', '--https-port', '4613']
  github = await startGitHub(PANEL)
  server = spawn('../target/debug/plainship', ['serve', '--data', data, ...ports], {
    env: { ...process.env, PLAINSHIP_GITHUB_API: github.url },
  })
  setupUrl = await new Promise((resolve, reject) => {
    let output = ''
    server.stderr!.on('data', (chunk) => {
      output += chunk
      if (output.includes('Plainship is at')) {
        resolve(readFileSync(join(data, 'setup-link'), 'utf8').trim())
      }
    })
    server.on('exit', () => reject(new Error(`The server stopped: ${output}`)))
  })
})

test.afterAll(async () => {
  // While it runs, it starts its proxy again.
  const ended = once(server, 'exit')
  server.kill()
  await ended
  github.close()
  // A test that failed midway leaves its app running.
  const format = '{{.Names}} {{.Label "plainship.proxy"}}'
  const all = execFileSync('docker', ['ps', '-a', '--format', format], { encoding: 'utf8' })
  for (const line of all.split('\n')) {
    const container = line.split(' ')[0]!
    const isProxy = line.includes(basename(data))
    if (isProxy || container.startsWith(`plainship-${NAME}-`)) {
      execFileSync('docker', ['rm', '-fv', container])
    }
    if (isProxy) {
      const instance = container.replace('plainship-proxy-', '')
      execFileSync('docker', ['rm', '-f', `plainship-builder-${instance}`])
      const volumes = [`plainship-certificates-${instance}`, `plainship-builder-${instance}`]
      execFileSync('docker', ['volume', 'rm', '-f', ...volumes])
    }
  }
  rmSync(data, { recursive: true })
})

/** Goes through this screen with Tab, and gives what it missed or did not show. */
async function walk(page: Page): Promise<string[]> {
  const focused = await page.evaluateHandle(() => document.activeElement as HTMLElement | null)
  const count = await page.evaluate(() => {
    const controls = 'a[href], button, input, select, summary, [tabindex="0"]'
    const all = [...document.querySelectorAll<HTMLElement>(controls)].filter((el) => {
      // Of a group of choices, Tab only stops at the chosen one.
      const skipped = el.matches(':disabled, [type=radio]:not(:checked)')
      return !skipped && el.checkVisibility({ visibilityProperty: true })
    })
    all.forEach((el) => el.setAttribute('data-missed', ''))
    ;(document.activeElement as HTMLElement | null)?.blur()
    return all.length
  })
  const unseen: string[] = []
  // Some fields, like a time, have more than one stop.
  for (let i = 0; i < count * 2 + 5; i++) {
    await page.keyboard.press('Tab')
    const hidden = await page.evaluate(() => {
      const el = document.activeElement
      if (!el?.hasAttribute('data-missed')) return null
      el.removeAttribute('data-missed')
      const parents = [el, el.parentElement!, el.closest('label, .panel') ?? el]
      const isShown = parents.some((el) => getComputedStyle(el).outlineStyle !== 'none')
      return isShown ? null : `not visible: ${el.outerHTML}`
    })
    if (hidden) unseen.push(hidden)
  }
  await focused.evaluate((el) => el?.focus())
  return page.evaluate((unseen) => {
    const missed = [...document.querySelectorAll('[data-missed]')]
    missed.forEach((el) => el.removeAttribute('data-missed'))
    return [...unseen, ...missed.map((el) => `not reached: ${el.outerHTML}`)]
  }, unseen)
}

/** Checks this screen in both themes, with the keyboard, and on a phone. */
async function review(page: Page) {
  for (const colorScheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme, reducedMotion: 'reduce' })
    const { violations } = await new AxeBuilder({ page }).analyze()
    const found = violations.flatMap(({ id, nodes }) => nodes.map((n) => `${id}: ${n.html}`))
    expect(found, `${page.url()} in ${colorScheme} mode`).toEqual([])
  }
  expect(await walk(page), `${page.url()} with the keyboard`).toEqual([])
  await page.setViewportSize({ width: 360, height: 780 })
  const overflow = () => page.evaluate(() => document.documentElement.scrollWidth - innerWidth)
  await expect.poll(overflow, `${page.url()} on a phone`).toBeLessThanOrEqual(0)
  await page.setViewportSize({ width: 1280, height: 800 })
}

test('a pasted .env keeps every value, and says what it leaves out', () => {
  const file = [
    '# comment',
    'PLAIN=a #b',
    'export MODE=fast # why',
    'TOKEN="a b" # note',
    'EMPTY=',
    'NOTHING= # later',
    "SINGLE='a#b\\n'",
    'URL=postgres://u:p#1@h/db',
    'LINES="one\\ntwo"',
    'JSON={"a":"b"}',
    'KEY="-----BEGIN KEY-----',
    'abcDEF123==',
    '-----END KEY-----"',
    'MY-NAME=1',
    'LAST=1',
  ].join('\r\n')
  const { variables, ignored } = parseEnv(file)
  expect(Object.fromEntries(variables.map(({ key, value }) => [key, value]))).toEqual({
    PLAIN: 'a',
    MODE: 'fast',
    TOKEN: 'a b',
    EMPTY: '',
    NOTHING: '',
    SINGLE: 'a#b\\n',
    URL: 'postgres://u:p#1@h/db',
    LINES: 'one\ntwo',
    JSON: '{"a":"b"}',
    KEY: '-----BEGIN KEY-----\nabcDEF123==\n-----END KEY-----',
    LAST: '1',
  })
  expect(ignored).toEqual(['MY-NAME'])
})

test('from the setup link to a running app, and back to nothing', async ({ page }) => {
  await page.goto(setupUrl)
  await review(page)
  await page.getByLabel('Email').fill('owner@example.com')
  await page.getByLabel('Password').fill('a long test password')
  await page.getByRole('button', { name: 'Create account' }).click()

  await expect(page.getByRole('heading', { name: 'Launch your first app' })).toBeVisible()
  expect(page.url()).not.toContain('setup')
  await review(page)

  await page.getByRole('link', { name: 'New app' }).last().click()
  await review(page)
  await page.getByText('Docker image').click()
  await page.getByLabel('What are we launching?').fill(IMAGE)
  await review(page)
  await page.keyboard.press('Enter')
  await page.getByLabel('Give it a name').fill(NAME)
  await review(page)
  await page.keyboard.press('Enter')
  await expect(page.getByRole('heading', { name: `${NAME} is running` })).toBeVisible({
    timeout: 60_000,
  })
  await review(page)

  await page.getByRole('link', { name: `Open ${NAME}` }).click()
  const logs = page.getByRole('list', { name: `Logs of ${NAME}` })
  await expect(logs).toContainText('nginx')
  await page.getByLabel('Search in the logs').fill('START WORKER')
  await expect(logs.getByRole('listitem').first()).toContainText('start worker')
  await expect(logs).not.toContainText('using the')
  await page.getByLabel('Search in the logs').fill('not in there')
  await expect(page.getByText('Nothing in the logs matches')).toBeVisible()
  await page.getByLabel('Search in the logs').clear()
  await review(page)

  // Back to a moment, with the mouse and with the keyboard.
  await expect(page.getByRole('button', { name: /\d MB Memory/ })).toBeVisible({ timeout: 20_000 })
  await page.getByRole('link', { name: 'History' }).click()
  await page.getByRole('button', { name: 'See this moment' }).last().click()
  await expect(page.getByText('This is how it was today')).toBeVisible()
  await expect(page.getByRole('heading', { name: `Deploying ${NAME}` })).toBeVisible()
  await expect(page.getByRole('link', { name: 'Environment' })).toBeHidden()
  await review(page)
  await page.getByRole('button', { name: 'Back to now' }).click()
  await expect(page.getByRole('heading', { name: `${NAME} is running` })).toBeVisible()
  await page.getByRole('slider', { name: 'Moment to show' }).focus()
  await page.keyboard.press('Home')
  await expect(page.getByRole('heading', { name: `${NAME} was not here yet` })).toBeVisible()
  await page.keyboard.press('End')
  await expect(page.getByRole('heading', { name: `${NAME} is running` })).toBeVisible()

  await page.getByRole('link', { name: 'Domains' }).click()
  await page.getByLabel('Domain', { exact: true }).fill(`https://${NAME}.localhost/menu`)
  await review(page)
  await page.getByRole('button', { name: 'Add domain' }).click()
  await expect(page.getByText('Secured with HTTPS')).toBeVisible({ timeout: 60_000 })
  await expect(page.getByRole('link', { name: 'Visit' })).toHaveAttribute(
    'href',
    `https://${NAME}.localhost`,
  )
  await review(page)

  await page.getByRole('link', { name: 'Environment' }).click()
  const name = page.getByLabel('Name of variable 1')
  await name.evaluate((input) => {
    const clipboardData = new DataTransfer()
    clipboardData.setData('text', '# comment\nTOKEN="a b"\nexport MODE=fast # why\n')
    input.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true }))
  })
  await expect(page.getByLabel('Value of TOKEN')).toHaveValue('a b')
  await expect(page.getByLabel('Value of MODE')).toHaveValue('fast')
  await review(page)
  // What was not saved is still there after a look at something else.
  await page.getByRole('link', { name: 'Domains' }).click()
  await page.getByRole('link', { name: 'Environment' }).click()
  await expect(page.getByLabel('Value of TOKEN')).toHaveValue('a b')
  await page.getByRole('button', { name: 'Save' }).click()
  await expect(page.getByRole('heading', { name: `Deploying ${NAME}` })).toBeVisible()
  await expect(page.getByRole('heading', { name: `${NAME} is running` })).toBeVisible({
    timeout: 60_000,
  })
  await page.reload()
  await expect(page.getByLabel('Value of MODE')).toHaveValue('fast')

  // One that fails leaves the app as it was, and is what comes back with Try again.
  const missing = { data: { image: 'plainship.invalid/nothing:1' } }
  const failing = await page.request.post(`${PANEL}/api/apps/${NAME}/deploy`, missing)
  expect(failing.ok()).toBe(true)
  await expect(page.getByRole('button', { name: 'Try again' })).toBeVisible({ timeout: 60_000 })
  await expect(page.getByRole('link', { name: 'Visit' })).toBeVisible()
  await review(page)
  await page.getByRole('button', { name: 'Try again' }).click()
  await expect(page.getByRole('heading', { name: `Deploying ${NAME}` })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Try again' })).toBeVisible({ timeout: 60_000 })
  const { deploys } = await (await page.request.get(`${PANEL}/api/apps/${NAME}`)).json()
  expect(deploys[0].image).toBe(deploys[1].image)
  await page.getByRole('button', { name: 'Restart' }).click()
  await expect(page.getByRole('heading', { name: `${NAME} is running` })).toBeVisible({
    timeout: 60_000,
  })

  await page.getByRole('link', { name: 'Domains' }).click()
  await page.getByRole('button', { name: `Remove ${NAME}.localhost` }).click()
  await review(page)
  await page.getByRole('button', { name: 'Yes, remove it' }).click()
  await expect(page.getByRole('heading', { name: 'Give it a domain' })).toBeVisible()

  await page.getByRole('button', { name: 'Stop' }).click()
  await expect(page.getByRole('heading', { name: `${NAME} is stopped` })).toBeVisible({
    timeout: 30_000,
  })
  await page.getByRole('link', { name: 'Deploys' }).click()
  await expect(page.getByText('Current')).toBeVisible()
  await page.getByRole('button', { name: 'Log' }).first().click()
  await expect(page.getByText('This version is running')).toBeVisible()
  await review(page)

  await page.getByRole('link', { name: 'All apps', exact: true }).click()
  await expect(page.getByText('Stopped', { exact: true })).toBeVisible()
  await review(page)
  await page.getByRole('link', { name: NAME }).click()

  await page.getByRole('link', { name: 'Settings' }).last().click()
  await page.getByLabel('CPU cores').fill('0.5')
  await page.keyboard.press('Enter')
  await expect(page.getByRole('button', { name: 'Save' }).first()).toBeEnabled()
  await page.reload()
  await expect(page.getByLabel('CPU cores')).toHaveValue('0.5')
  await page.getByRole('button', { name: 'Delete app' }).click()
  await review(page)
  await page.getByRole('button', { name: `Yes, delete ${NAME}` }).click()
  await expect(page.getByRole('heading', { name: 'Launch your first app' })).toBeVisible({
    timeout: 30_000,
  })

  await page.getByRole('link', { name: 'Settings' }).click()
  await expect(page.getByRole('heading', { name: 'Address of this panel' })).toBeVisible()
  await page.getByLabel('Webhook').fill(`${github.url}/hook`)
  await page.getByLabel('Memory above').fill('80')
  await page.getByText('Server that sends the email').click()
  await review(page)
  await page.getByRole('button', { name: 'Save and send a test' }).click()
  await expect(page.getByText(/a test is on its way|did not work/)).toBeVisible()
  await expect(page.getByLabel('Webhook')).toHaveValue(`${new URL(github.url).origin}/…`)
  await page.getByLabel('Days to keep').fill('30')
  await page.getByRole('button', { name: 'Save', exact: true }).last().click()
  await expect(page.getByText('Saved.', { exact: true })).toBeVisible()
  await page.getByLabel('Current password').fill('not this one')
  await page.getByLabel('New password').fill('another long password')
  await page.keyboard.press('Enter')
  await expect(page.getByText('The current password is not right')).toBeVisible()
  await page.getByLabel('Current password').fill('a long test password')
  await page.keyboard.press('Enter')
  await expect(page.getByText('Your password is changed')).toBeVisible()
  await page.reload()
  await expect(page.getByLabel('Memory above')).toHaveValue('80')
  await expect(page.getByLabel('Days to keep')).toHaveValue('30')

  // Every tab closes with it.
  const other = await page.context().newPage()
  await other.goto(`${PANEL}/settings`)
  await expect(other.getByRole('heading', { name: 'Address of this panel' })).toBeVisible()
  await page.getByRole('button', { name: 'Sign out' }).click()
  await expect(page.getByRole('heading', { name: 'Welcome back' })).toBeVisible()
  await expect(other.getByRole('heading', { name: 'Welcome back' })).toBeVisible()
})

/** Starts a real S3 server, and gives its address. */
function startStorage(): string {
  const docker = (...args: string[]) => execFileSync('docker', args, { encoding: 'utf8' }).trim()
  docker('run', '-d', '--name', STORAGE, '-p', '127.0.0.1::9000', ...STORAGE_KEYS, STORAGE_IMAGE)
  // It keeps each bucket in a folder.
  docker('exec', STORAGE, 'mkdir', '-p', '/data/backups')
  return `http://${docker('port', STORAGE, '9000/tcp')}`
}

async function signIn(page: Page) {
  await page.goto(PANEL)
  await page.getByLabel('Email').fill('owner@example.com')
  await page.getByLabel('Password').fill('another long password')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page.getByRole('button', { name: 'Sign out' })).toBeVisible()
}

test('from a repository to two versions, and back to the first', async ({ page }) => {
  test.setTimeout(180_000)
  const app = `${NAME}-code`
  const running = page.getByRole('heading', { name: `${app} is running` })
  await signIn(page)
  await page.goto(`${PANEL}/settings`)
  await expect(page.getByRole('button', { name: 'Connect GitHub' })).toBeDisabled()

  // The button sends a form to github.com, so the test does that part.
  const options = { data: { domain: `panel-${NAME}.localhost` } }
  expect((await page.request.put(`${PANEL}/api/panel/domain`, options)).ok()).toBe(true)
  const { state } = await (await page.request.post(`${PANEL}/api/github/manifest`)).json()
  await page.goto(`${PANEL}/github?code=right-code&state=${state}`)
  await page.getByRole('button', { name: 'acme/shop' }).waitFor()
  await review(page)
  await page.getByRole('button', { name: 'acme/shop' }).click()
  await expect(page.getByLabel('Give it a name')).toHaveValue('shop')
  await page.getByLabel('Give it a name').fill(app)
  await review(page)
  github.commit('Open the shop', { Dockerfile: `FROM ${IMAGE}\nRUN echo one > /one\n` })
  await page.getByRole('button', { name: 'Launch' }).click()
  await expect(page.getByRole('heading', { name: `Launching ${app}` })).toBeVisible()
  await expect(running).toBeVisible({ timeout: 120_000 })
  await page.getByRole('link', { name: `Open ${app}` }).click()
  await expect(page.getByText('Open the shop')).toBeVisible()

  let logRequests = 0
  page.on('request', (request) => (logRequests += +/deploys\/\d+\/log/.test(request.url())))
  github.commit('Sell more', { Dockerfile: `FROM ${IMAGE}\nRUN echo two > /two\n` })
  await page.getByRole('link', { name: 'Deploys' }).click()
  await page.getByRole('button', { name: 'Deploy', exact: true }).click()
  await expect(page.getByRole('heading', { name: `Deploying ${app}` })).toBeVisible()
  await expect(page.getByRole('list', { name: 'Log of Sell more' })).toContainText('echo two')
  await expect(running).toBeVisible({ timeout: 60_000 })
  await review(page)
  await page.getByRole('button', { name: 'Go back to this' }).click()
  await expect(page.getByText('brought back')).toBeVisible()
  await expect(running).toBeVisible({ timeout: 60_000 })
  expect(logRequests, 'a finished log is not asked for again').toBeLessThanOrEqual(3)

  await page.goto(`${PANEL}/apps/${app}/settings`)
  await expect(page.getByLabel('Branch')).toHaveValue('main')
  await review(page)
  await page.goto(`${PANEL}/settings`)
  await expect(page.getByText('Connected as plainship-test')).toBeVisible()
  await review(page)
  expect((await page.request.delete(`${PANEL}/api/apps/${app}`)).ok()).toBe(true)
})

test('from an empty database to a restored one, and back', async ({ page }) => {
  test.setTimeout(180_000)
  const [app, database] = [`${NAME}-site`, `${NAME}-db`]
  const endpoint = startStorage()
  await signIn(page)
  const image = { data: { name: app, image: IMAGE, memory_mb: 64 } }
  expect((await page.request.post(`${PANEL}/api/apps`, image)).ok()).toBe(true)

  await page.goto(`${PANEL}/new`)
  await page.getByText('Database').click()
  await review(page)
  await page.getByRole('button', { name: 'PostgreSQL' }).click()
  await page.getByLabel('Give it a name').fill(database)
  await expect(page.getByLabel('18')).toBeChecked()
  await review(page)
  await page.getByRole('button', { name: 'Launch' }).click()
  await page.getByRole('link', { name: `Open ${database}` }).click({ timeout: 90_000 })

  // The app gets the address, and what it already has is not replaced.
  const address = page.getByLabel('Address with the password')
  await expect(address).toHaveValue(new RegExp(`^postgres://postgres:.+@${database}:5432/app$`))
  await expect(address).toHaveAttribute('type', 'password')
  await page.getByLabel('App', { exact: true }).selectOption(app)
  await review(page)
  await page.getByRole('button', { name: 'Connect', exact: true }).click()
  await expect(page.getByText(`${app} knows how to reach`)).toBeVisible()
  const env = await (await page.request.get(`${PANEL}/api/apps/${app}/env`)).json()
  expect(env).toEqual([{ key: 'DATABASE_URL', value: await address.inputValue() }])

  await page.getByRole('link', { name: 'Backups' }).click()
  await expect(page.getByText('Choose where backups go')).toBeVisible()
  await review(page)
  await page.getByRole('link', { name: 'Open settings' }).click()
  await page.getByLabel('Endpoint').fill(endpoint)
  await page.getByLabel('Bucket').fill('backups')
  await page.getByLabel('Access key').fill('plainship-test')
  await page.getByLabel('Secret key').fill('not this one')
  await page.keyboard.press('Enter')
  await expect(page.getByRole('alert')).toBeVisible()
  await page.getByLabel('Secret key').fill('only-for-this-test')
  await page.keyboard.press('Enter')
  await expect(page.getByText('Plainship wrote a file there')).toBeVisible()
  await expect(page.getByLabel('Secret key')).toHaveValue('')
  await review(page)

  await page.goto(`${PANEL}/apps/${database}/backups`)
  await page.getByLabel('Keep the last').fill('5')
  await page.getByLabel('At', { exact: true }).fill('04:30')
  await page.getByRole('button', { name: 'Save' }).click()
  await expect(page.getByText('Saved.')).toBeVisible()
  await page.getByRole('button', { name: 'Back up now' }).click()
  await expect(page.getByRole('heading', { name: 'Backing up' })).toBeVisible()
  await expect(page.getByText('restored in a test')).toBeVisible({ timeout: 60_000 })
  await page.reload()
  await expect(page.getByLabel('Keep the last')).toHaveValue('5')
  await expect(page.getByLabel('At', { exact: true })).toHaveValue('04:30')
  await page.getByRole('button', { name: /^Restore / }).click()
  await review(page)
  await page.getByRole('button', { name: 'Yes, restore it' }).click()
  await expect(page.getByRole('heading', { name: `Restoring ${database}` })).toBeVisible()
  const switchBack = page.getByRole('button', { name: /^Switch to it, in use until/ })
  await expect(switchBack).toBeEnabled({ timeout: 60_000 })
  await review(page)
  await switchBack.click()
  await expect(page.getByRole('heading', { name: `Deploying ${database}` })).toBeVisible()
  await expect(page.getByRole('heading', { name: `${database} is running` })).toBeVisible({
    timeout: 60_000,
  })

  // Folders make the same possible for an app.
  await page.goto(`${PANEL}/apps/${app}/settings`)
  await page.getByRole('button', { name: 'Add folder' }).click()
  await page.getByRole('textbox', { name: 'Folder 1' }).fill('/usr/share/nginx/html')
  await review(page)
  await page.locator('form', { hasText: 'Folders to keep' }).getByText('Save').click()
  await expect(page.getByRole('link', { name: 'Backups' })).toBeVisible()
  await expect(page.getByRole('heading', { name: `${app} is running` })).toBeVisible({
    timeout: 60_000,
  })

  await page.goto(`${PANEL}/apps/${database}/settings`)
  await page.getByRole('button', { name: 'Delete database' }).click()
  await expect(page.getByRole('button', { name: 'Yes, delete' })).toBeDisabled()
  await review(page)
  await page.getByLabel(`Type ${database} to confirm`).fill(database)
  await page.getByRole('button', { name: 'Yes, delete' }).click()
  await expect(page.getByRole('link', { name: app })).toBeVisible({ timeout: 30_000 })
  await expect(page.getByRole('link', { name: database })).toBeHidden()
  expect((await page.request.delete(`${PANEL}/api/apps/${app}`)).ok()).toBe(true)
})

test('the chosen theme wins over the system and survives a reload', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'dark' })
  await signIn(page)
  await page.getByRole('button', { name: 'Switch to light mode' }).click()
  const background = () => page.evaluate(() => getComputedStyle(document.body).backgroundColor)
  expect(await background()).toBe('rgb(255, 255, 255)')
  await page.reload()
  await expect(page.getByRole('button', { name: 'Switch to dark mode' })).toBeVisible()
  expect(await background()).toBe('rgb(255, 255, 255)')
})

test('the assistant restarts an app, and deletes one only after a yes', async ({ page }) => {
  test.setTimeout(240_000)
  const app = `${NAME}-ask`
  const model = await startModel(app)
  await signIn(page)
  const created = await page.request.post(`${PANEL}/api/apps`, {
    data: { name: app, image: IMAGE, memory_mb: 128 },
  })
  expect(created.status()).toBe(201)

  // Without a model, it leads to the place where one is connected.
  const chat = page.getByRole('complementary', { name: 'Assistant' })
  await page.keyboard.press('ControlOrMeta+i')
  await expect(chat.getByRole('heading', { name: 'Run your server by talking' })).toBeVisible()
  await review(page)
  await chat.getByRole('link', { name: 'Connect a model' }).click()
  await page.getByLabel('Provider').selectOption('other')
  await page.getByLabel('Address', { exact: true }).fill(model.url)
  await page.getByLabel('Key', { exact: true }).fill('a wrong key')
  await page.getByRole('button', { name: 'Choose a model' }).click()
  await expect(page.locator('#assistant').getByRole('alert')).toBeVisible()
  await page.getByLabel('Key', { exact: true }).fill('key-of-the-test')
  await page.getByRole('button', { name: 'Choose a model' }).click()
  await page.getByRole('combobox', { name: 'Model' }).selectOption('large-model')
  await page.getByLabel('Limit for a month').fill('5')
  await page.getByLabel('it reads').fill('1')
  await page.getByLabel('it writes').fill('2')
  await review(page)
  await page.locator('#assistant').getByRole('button', { name: 'Save' }).click()

  // It answers, and what it writes never becomes a part of the page.
  await expect(chat.getByRole('heading', { name: 'What do you need?' })).toBeVisible()
  await review(page)
  await chat.getByRole('button', { name: 'Is everything all right?' }).click()
  await expect(chat.getByRole('cell', { name: 'Running' })).toBeVisible()
  await expect(chat.getByText('<img src=x')).toBeVisible()
  await expect(chat.locator('img')).toHaveCount(0)
  await review(page)

  // It stays when the page changes.
  await chat.getByRole('link', { name: 'its page' }).click()
  await expect(page.getByRole('heading', { name: `${app} is running` })).toBeVisible({
    timeout: 60_000,
  })
  await expect(chat.getByRole('cell', { name: 'Running' })).toBeVisible()

  const message = chat.getByLabel('Message', { exact: true })
  await message.fill('Restart it')
  await chat.getByRole('button', { name: 'Send' }).click()
  const step = chat.getByRole('button', { name: `Restart ${app}` })
  await step.click()
  await expect(chat.getByLabel(`Answer to: Restart ${app}`)).toBeVisible()

  await message.fill('Write something long')
  await chat.getByRole('button', { name: 'Send' }).click()
  await chat.getByRole('button', { name: 'Stop' }).click()
  await expect(chat.getByRole('button', { name: 'Send' })).toBeVisible()

  await message.fill('The password is hunter2-hunter2')
  await chat.getByRole('button', { name: 'Send' }).click()
  await expect(chat.getByRole('link', { name: 'Open the variables' })).toBeVisible()
  await review(page)
  await chat.getByRole('button', { name: 'Change the message' }).click()

  // A no changes nothing, and the page still shows the app.
  await message.fill('Delete it')
  await chat.getByRole('button', { name: 'Send' }).click()
  const question = chat.getByRole('region', { name: `Delete ${app}` })
  await expect(question).toContainText('This cannot be undone')
  await review(page)
  await page.waitForTimeout(600)
  await question.getByRole('button', { name: 'Cancel' }).click()
  await expect(chat.getByText('That is up to you.')).toBeVisible()
  await expect(chat.getByText('Not done')).toBeVisible()
  expect((await page.request.get(`${PANEL}/api/apps/${app}`)).ok()).toBe(true)

  await message.fill('Delete it anyway')
  await chat.getByRole('button', { name: 'Send' }).click()
  // A click right after the question appears does not count.
  await expect(question).toBeVisible()
  await page.waitForTimeout(600)
  await question.getByRole('button', { name: 'Confirm' }).click()
  await expect(page.getByRole('heading', { name: `There is no ${app} here` })).toBeVisible({
    timeout: 30_000,
  })

  // Conversations stay until somebody deletes them.
  await chat.getByRole('button', { name: 'Earlier conversations' }).click()
  await review(page)
  await chat.getByRole('button', { name: 'Delete Is everything all right?' }).click()
  await chat.getByRole('button', { name: 'Yes, delete it' }).click()
  await expect(chat.getByText('Your conversations will be here.')).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(chat).toBeHidden()

  // Another program gets in with a token, and only while it exists.
  await page.goto(`${PANEL}/settings`)
  await page.getByLabel('Name', { exact: true }).fill('Claude')
  await page.getByRole('button', { name: 'Create a token' }).click()
  const token = await page.getByLabel('Token', { exact: true }).inputValue()
  await review(page)
  await page.getByRole('button', { name: 'I have it' }).click()
  const list = () =>
    page.request.post(`${PANEL}/mcp`, {
      headers: { authorization: `Bearer ${token}` },
      data: { jsonrpc: '2.0', id: 1, method: 'tools/list' },
    })
  expect((await list()).status()).toBe(200)
  await page.getByRole('button', { name: 'Remove Claude' }).click()
  await page.getByRole('button', { name: 'Yes, remove it' }).click()
  await expect(page.getByRole('button', { name: 'Remove Claude' })).toBeHidden()
  expect((await list()).status()).toBe(404)
  model.close()
})
