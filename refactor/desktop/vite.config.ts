import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import { execFile } from 'node:child_process'
import type { Plugin } from 'vite'

function conversationPilot(): Plugin {
  return {
    name: 'lanxi-conversation-pilot',
    configureServer(server) {
      const executable = process.env.LANXI_P2_SYNC_EXE
      const project = process.env.LANXI_P2_PROJECT
      if (!executable || !project) return
      server.middlewares.use('/local/conversations', (request, response) => {
        const host = request.headers.host ?? ''
        const origin = `http://${host}`
        if (!/^127\.0\.0\.1:\d+$/.test(host) || request.method !== 'GET' ||
            (request.headers.origin && request.headers.origin !== origin)) {
          response.writeHead(403).end()
          return
        }
        const url = new URL(request.url ?? '/', origin)
        const args = ['conversation', 'status']
        if (url.pathname === '/messages') {
          const thread = url.searchParams.get('thread')
          if (!thread) {
            response.writeHead(400).end()
            return
          }
          args.splice(1, 1, 'messages', '--thread-id', thread)
        } else if (url.pathname !== '/status') {
          response.writeHead(404).end()
          return
        }
        execFile(executable, [...args, '--project-dir', project, '--json'],
          { timeout: 15000, windowsHide: true }, (error, stdout) => {
            response.writeHead(error ? 502 : 200, {
              'Content-Type': 'application/json; charset=utf-8',
              'Cache-Control': 'no-store',
            }).end(error ? JSON.stringify({ error: '会话队列读取失败' }) : stdout)
          })
      })
    },
  }
}

export default defineConfig(({ command }) => ({
  plugins: [vue(), conversationPilot()],
  server: {
    host: '127.0.0.1',
    port: 5173,
  },
  define: {
    'import.meta.env.VITE_LANXI_P2_PILOT': JSON.stringify(
      command === 'serve' && Boolean(process.env.LANXI_P2_SYNC_EXE && process.env.LANXI_P2_PROJECT),
    ),
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
  },
}))
