import { defineConfig } from 'vite'

// N-27：tauri.conf.json 已移除 devUrl，生产统一加载内嵌 dist；
// 此端口仅用于 `vite dev` 独立预览，不再被 Tauri 指向。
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
