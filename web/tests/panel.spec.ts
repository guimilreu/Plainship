import { type ChildProcess, execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'
import { AxeBuilder } from '@axe-core/playwright'
import { type Page, expect, test } from '@playwright/test'
import { type FakeGitHub, startGitHub } from './github'

const IMAGE = 'nginx:1.29-alpine'
const NAME = `web-${process.pid}`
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
      const url = /http:\S+#setup=\S+/.exec(output)
      if (url) resolve(url[0])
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
      execFileSync('docker', ['rm', '-f', container])
    }
    if (isProxy) {
      const instance = container.replace('plainship-proxy-', '')
      execFileSync('docker', ['rm', '-f', `plainship-builder-${instance}`])
      const volumes = [`plainship-certificates-${instance}`, `plainship-builds-${instance}`]
      execFileSync('docker', ['volume', 'rm', '-f', ...volumes])
    }
  }
  rmSync(data, { recursive: true })
})

/** Checks this screen in both themes and on a phone. */
async function review(page: Page) {
  for (const colorScheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme, reducedMotion: 'reduce' })
    const { violations } = await new AxeBuilder({ page }).analyze()
    const found = violations.flatMap(({ id, nodes }) => nodes.map((n) => `${id}: ${n.html}`))
    expect(found, `${page.url()} in ${colorScheme} mode`).toEqual([])
  }
  await page.setViewportSize({ width: 375, height: 812 })
  const overflow = () => page.evaluate(() => document.documentElement.scrollWidth - innerWidth)
  await expect.poll(overflow, `${page.url()} on a phone`).toBeLessThanOrEqual(0)
  await page.setViewportSize({ width: 1280, height: 800 })
}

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
  await page.getByRole('button', { name: 'Save' }).click()
  await expect(page.getByRole('heading', { name: `Deploying ${NAME}` })).toBeVisible()
  await expect(page.getByRole('heading', { name: `${NAME} is running` })).toBeVisible({
    timeout: 60_000,
  })
  await page.reload()
  await expect(page.getByLabel('Value of MODE')).toHaveValue('fast')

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
  await page.getByRole('button', { name: 'Save' }).click()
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
  await page.getByLabel('Days to keep').fill('30')
  await page.getByRole('button', { name: 'Save', exact: true }).last().click()
  await expect(page.getByLabel('Days to keep')).toBeEnabled()
  await page.reload()
  await expect(page.getByLabel('Memory above')).toHaveValue('80')
  await expect(page.getByLabel('Days to keep')).toHaveValue('30')

  await page.getByRole('button', { name: 'Sign out' }).click()
  await expect(page.getByRole('heading', { name: 'Welcome back' })).toBeVisible()
})

async function signIn(page: Page) {
  await page.goto(PANEL)
  await page.getByLabel('Email').fill('owner@example.com')
  await page.getByLabel('Password').fill('a long test password')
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
