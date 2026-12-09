import { defineConfig } from 'vite'

// Tauri 开发时前端跑在固定端口，供 tauri.conf.json 的 devUrl 指向。
const host = process.env.TAURI_DEV_HOST

export default defineConfig({
  // Tauri 打包后用自定义协议加载 dist，必须是相对路径；
  // 绝对路径 /assets/xxx 在 tauri://localhost 下会 404（白屏且无样式）。
  base: './',
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: 'ws', host, port: 1421 } : undefined,
    watch: { ignored: ['**/src-tauri/**'] },
  },
  build: {
    // WebView2 基于 Chromium，target 对齐即可
    target: 'chrome110',
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
  },
})
