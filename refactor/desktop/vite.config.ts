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
      let sending = false
      server.middlewares.use('/local/conversations', async (request, response) => {
        const host = request.headers.host ?? ''
        const origin = `http://${host}`
        if (!/^127\.0\.0\.1:\d+$/.test(host) ||
            (request.headers.origin && request.headers.origin !== origin)) {
          response.writeHead(403).end()
          return
        }
        const url = new URL(request.url ?? '/', origin)
        const args = ['conversation', 'status']
        let content: string | undefined
        if (request.method === 'POST' && url.pathname === '/send') {
          if (request.headers.origin !== origin ||
              request.headers['content-type'] !== 'application/json' ||
              !process.env.LANXI_NATIVE_BRIDGE || sending) {
            response.writeHead(sending ? 409 : 403).end()
            return
          }
          sending = true
          try {
            const buffers: Buffer[] = []
            let size = 0
            for await (const chunk of request) {
              const buffer = Buffer.from(chunk)
              size += buffer.length
              if (size > 16384) {
                response.writeHead(413).end()
                return
              }
              buffers.push(buffer)
            }
            const body = JSON.parse(Buffer.concat(buffers).toString('utf8'))
            if (!/^[a-zA-Z0-9_-]{1,128}$/.test(body?.threadId ?? '') ||
                !/^[a-zA-Z0-9_-]{1,128}$/.test(body?.itemId ?? '') ||
                typeof body?.content !== 'string' || !body.content.trim() ||
                Buffer.byteLength(body.content) > 8192) {
              response.writeHead(400).end()
              return
            }
            content = body.content
            args.splice(1, 1, 'send', '--thread-id', body.threadId, '--item-id', body.itemId, '--content-stdin')
          } catch {
            response.writeHead(400).end()
            return
          } finally {
            if (content === undefined) sending = false
          }
        } else if (request.method !== 'GET') {
          response.writeHead(405).end()
          return
        } else if (url.pathname === '/messages') {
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
        const child = execFile(executable, [...args, '--project-dir', project, '--json'],
          { timeout: content === undefined ? 15000 : 60000, windowsHide: true }, (error, stdout) => {
            if (content !== undefined) sending = false
            response.writeHead(error ? 502 : 200, {
              'Content-Type': 'application/json; charset=utf-8',
              'Cache-Control': 'no-store',
            }).end(error ? JSON.stringify({ error: '会话队列读取失败' }) : stdout)
          })
        child.stdin?.on('error', () => {})
        child.stdin?.end(content)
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
