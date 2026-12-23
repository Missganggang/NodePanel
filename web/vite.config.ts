import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [react()],
  // The panel serves this below a secret path that is only known at run time.
  base: './',
  build: { chunkSizeWarningLimit: 2000 },
  server: {
    // `pnpm dev` with PANEL=https://127.0.0.1:8443/<admin path> talks to a running panel. Its
    // session cookie is bound to the secret path, which does not exist here.
    proxy: process.env.PANEL
      ? { '/api': { target: process.env.PANEL, secure: false, changeOrigin: true, cookiePathRewrite: '/' } }
      : undefined,
  },
})
