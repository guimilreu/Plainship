import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [react()],
  build: {
    // The panel's security policy refuses files embedded as data: addresses.
    assetsInlineLimit: 0,
    // The licenses of the packages and fonts have to come with them.
    license: { fileName: 'licenses.md' },
    // Older targets turn light-dark() into something that ignores color-scheme,
    // and the theme button stops working.
    cssTarget: ['chrome125', 'edge125', 'firefox128', 'safari18'],
  },
  server: {
    proxy: { '/api': 'http://127.0.0.1:4600' },
  },
})
