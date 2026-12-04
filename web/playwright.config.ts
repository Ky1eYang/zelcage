import fs from 'node:fs'
import { defineConfig } from '@playwright/test'

const chromePath = '/usr/bin/google-chrome-stable'

export default defineConfig({
  testDir: './e2e',
  timeout: 60_000,
  workers: 1,
  use: {
    headless: true,
    viewport: { width: 1280, height: 800 },
    ...(fs.existsSync(chromePath)
      ? {
          launchOptions: {
            executablePath: chromePath,
            args: ['--no-sandbox', '--disable-dev-shm-usage'],
          },
        }
      : {}),
  },
})
