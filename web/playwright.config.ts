import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: 'tests',
  timeout: 90_000,
  // The whole flow shares one server and one Docker.
  workers: 1,
  use: {
    channel: 'chrome',
    trace: 'retain-on-failure',
  },
})
