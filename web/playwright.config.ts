import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: 'tests',
  timeout: 240_000,
  // The whole flow shares one server and one Docker.
  workers: 1,
  use: {
    channel: 'chrome',
    actionTimeout: 10_000,
    trace: 'retain-on-failure',
  },
})
