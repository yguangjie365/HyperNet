/**
 * 应用入口：装配外壳与视图，接数据源。
 *
 * 数据源选择：
 * - 在 Tauri 中运行 → 调 `list_adapters` 拿真实网卡，再交给 MockSource 生成实时速率
 * - 浏览器中直接开 Vite → 用内置演示链路，便于纯前端调试
 */

import './styles/index.css'
import { h } from './lib/dom'
import { app } from './lib/app'
import { adaptersToLinks, demoLinks, type BridgeStatus, type CoreStatusProbe, type RawAdapter } from './lib/datasource'
import type { Link } from './lib/types'
import { createTitlebar } from './components/titlebar'
import { createSidebar } from './components/sidebar'
import { createStatusbar } from './components/statusbar'
import { createOverview } from './views/overview'
import { createDownloads } from './views/downloads'
import { createApps } from './views/apps'
import { createLinks } from './views/links'
import { createSettings } from './views/settings'
import type { View } from './views/types'

function isTauri(): boolean {
  return '__TAURI_INTERNALS__' in window
}

async function loadLinks(): Promise<Link[]> {
  if (!isTauri()) return demoLinks()
  try {
    const { invoke } = await import('@tauri-apps/api/core')
    const raw = await invoke<RawAdapter[]>('list_adapters')
    const links = adaptersToLinks(raw ?? [], true)
    return links.length ? links : demoLinks()
  } catch (err) {
    console.warn('[HyPerNet] 网卡枚举失败，改用演示数据：', err)
    return demoLinks()
  }
}

async function boot(): Promise<void> {
  const tauri = isTauri()
  const links = await loadLinks()
  // Tauri 模式下先显示「未运行」，由探测结果决定；浏览器预览保留演示值。
  // tauri 标志同时驱动数据源的周期性网卡重枚举（连接热点/插拔网线后 UI 自动更新）
  app.init(links, !tauri, tauri)

  const views: View[] = [
    createOverview(),
    createDownloads(),
    createApps(),
    createLinks(),
    createSettings(),
  ]

  // 审查项 20：给每个视图补无障碍标题与 landmark 语义。各 view 根节点是
  // section，这里统一设置 role/aria-label 并插入视觉隐藏的 h1，不改内部布局。
  const viewTitles: Record<string, string> = {
    p1: '总览',
    p2: '下载接管',
    p3: '应用加速',
    p4: '链路详情',
    p5: '设置',
  }
  for (const v of views) {
    const title = viewTitles[v.el.id] || '页面'
    v.el.setAttribute('role', 'region')
    v.el.setAttribute('aria-label', title)
    const heading = h('h1', { class: 'sr-only' }, title)
    v.el.insertBefore(heading, v.el.firstChild)
  }

  const main = h('main', { class: 'main' }, ...views.map((v) => v.el))
  const root = document.getElementById('app')
  if (!root) throw new Error('缺少 #app 容器')

  root.append(createTitlebar(), h('div', { class: 'app-body' }, createSidebar(), main), createStatusbar())

  const activeView = (): View | undefined => views.find((v) => v.el.classList.contains('on'))

  app.onView((id) => {
    for (const v of views) v.el.classList.toggle('on', v.el.id === id)
    activeView()?.update(app.snapshot)
  })

  // 每秒只重绘当前可见视图，隐藏视图在切换时补一次
  app.onSnapshot((s) => {
    const current = activeView()
    if (current) current.update(s)
  })

  // Core 状态轮询：真实数据来自命名管道（经 Tauri 代理）
  if (tauri) {
    const { invoke } = await import('@tauri-apps/api/core')
    // 1s 轮询：Core 出口吞吐为 10s 滑动窗口，秒级刷新才能观察聚合曲线的真实变化。
    app.startCorePolling(() => invoke<CoreStatusProbe>('core_probe'), 1000)

    // Native Messaging 桥接注册状态：一次性探测（注册表/manifest 不会频繁变化）。
    // T-14：命令失败必须标成「检测失败」，不能把不可知报告成「未注册」。
    void invoke<BridgeStatus>('bridge_status')
      .then((s) => app.source.applyBridgeStatus(s))
      .catch((e) => {
        app.source.applyBridgeStatus({
          chrome_registered: false,
          edge_registered: false,
          origin_configured: false,
          probe_failed: true,
          probe_error: e instanceof Error ? e.message : String(e),
        })
      })
  }
}

boot().catch((err) => {
  console.error('[HyPerNet] 启动失败', err)
  const root = document.getElementById('app')
  if (root) {
    root.textContent = `启动失败：${err instanceof Error ? err.message : String(err)}`
  }
})
