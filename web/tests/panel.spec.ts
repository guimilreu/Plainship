import { type ChildProcess, execFileSync, spawn } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'
import { AxeBuilder } from '@axe-core/playwright'
import { type Page, expect, test } from '@playwright/test'

const IMAGE = 'nginx:1.29-alpine'
const NAME = `web-${process.pid}`
const data = mkdtempSync(join(tmpdir(), 'plainship-'))
let server: ChildProcess
let setupUrl: string

test.beforeAll(async () => {
  const ports = ['--addr', '127.0.0.1:4611', '--http-port', '4612', '--https-port', '4613']
  server = spawn('../target/debug/plainship', ['serve', '--data', data, ...ports])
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

test.afterAll(() => {
  server.kill()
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
      const volume = container.replace('proxy', 'certificates')
      execFileSync('docker', ['volume', 'rm', volume])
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
  await expect(page.getByRole('list', { name: `Logs of ${NAME}` })).toContainText('nginx')
  await review(page)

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
  await review(page)

  await page.getByRole('button', { name: 'Sign out' }).click()
  await expect(page.getByRole('heading', { name: 'Welcome back' })).toBeVisible()
})

test('the chosen theme wins over the system and survives a reload', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'dark' })
  await page.goto('http://127.0.0.1:4611/')
  await page.getByLabel('Email').fill('owner@example.com')
  await page.getByLabel('Password').fill('a long test password')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await page.getByRole('button', { name: 'Switch to light mode' }).click()
  const background = () => page.evaluate(() => getComputedStyle(document.body).backgroundColor)
  expect(await background()).toBe('rgb(255, 255, 255)')
  await page.reload()
  await expect(page.getByRole('button', { name: 'Switch to dark mode' })).toBeVisible()
  expect(await background()).toBe('rgb(255, 255, 255)')
})
