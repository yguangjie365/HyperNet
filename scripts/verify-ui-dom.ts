/**
 * 下载页空状态互切回归（v4.26）：空状态出现后新任务到达，
 * 内容区必须重新显示真实任务信息（不得因 body 节点被销毁而空白）。
 * shim 通过 side-effect import 先于 UI 模块执行。
 *
 * 运行（从仓库根目录）：
 *   ESB=crates/hypernet-app/ui/node_modules/esbuild/bin/esbuild
 *   $ESB scripts/verify-ui-dom.ts --bundle --platform=node --format=cjs \
 *     --outfile=/tmp/vd.cjs && node /tmp/vd.cjs
 */
import './dom-shim'
import { createDownloads } from '../crates/hypernet-app/ui/src/views/downloads'
import { app } from '../crates/hypernet-app/ui/src/lib/app'
import type { Snapshot, DownloadTask } from '../crates/hypernet-app/ui/src/lib/types'

import { spawnSync } from 'node:child_process'
import { join } from 'node:path'

// v4.82（R4-12）：所有回归入口统一先过构建产物新鲜度门（extension + ui）。
// 用 cwd 定位脚本：本文件经 esbuild 打包到临时目录执行，import.meta.url 不可靠。
const _fresh = spawnSync(
  process.execPath,
  [join(process.cwd(), 'scripts', 'check-build-freshness.mjs')],
  { stdio: 'inherit' },
)
if (_fresh.status !== 0) {
  console.error('[verify] 构建产物过期，已中止回归：先构建 extension 与 ui 再重跑。')
  process.exit(1)
}

const El = (globalThis as any).El

let pass = 0, fail = 0
function ok(name: string, cond: boolean, detail = ''): void {
  if (cond) { pass++; console.log(`  PASS ${name}${detail ? ' :: ' + detail : ''}`) }
  else { fail++; console.log(`  FAIL ${name}${detail ? ' :: ' + detail : ''}`) }
}

const dl = (id: string, done: number, status: string): DownloadTask => ({
  kind: 'download', id, name: `${id}.exe`, ext: 'EXE',
  totalBytes: 1024 * 1024 * 1024, doneBytes: done, speed: 27.2,
  status: status as DownloadTask['status'], savePath: 'D:\\Downloads', resumable: true,
  shares: [{ id: 'a' as any, bytes: done * 0.55, speed: 15, streams: 4 }, { id: 'b' as any, bytes: done * 0.45, speed: 12.2, streams: 4 }],
  chunks: [{ n: 1, status: 'done', link: 'a' as any }],
  streams: [{ id: 1, link: 'a' as any, chunk: 1, rangeStart: 0, speed: 15 }],
})

const snapshot = (tasks: DownloadTask[]): Snapshot => ({
  links: [
    { id: 'a' as any, name: 'WLAN', kind: 'WIFI', ifIndex: 11, ipv4: '192.168.1.2', mtu: 1500, description: '', up: true, enabled: true, speed: 15, latencyMs: 12, lossPct: 0, totalBytes: 0, weight: 1 },
    { id: 'b' as any, name: 'USB', kind: 'USB', ifIndex: 14, ipv4: '10.44.148.209', mtu: 1500, description: '', up: true, enabled: true, speed: 12, latencyMs: 60, lossPct: 0, totalBytes: 0, weight: 1 },
  ],
  tasks,
  rules: [], totalSpeed: 27.2, avgSpeed: 27.2, peakSpeed: 27.2,
  history: { a: [15], total: [27] }, todayBytes: 0, savedSeconds: 0,
  completedTasks: 0, todayAppBytes: 0, appConnections: 0, rulesHit: 0, accelSeconds: 0,
  core: { running: true, mode: 'console', entry: '系统代理', pipe: '', version: '0.1.0', tunnel: null, uptimeSeconds: 0, sessions: 0, requests: 0, adapters: 0 },
  extensions: { edge: true, chrome: true, probed: true, probeFailed: false, originConfigured: true },
})

// T-12：脚本经 esbuild 只做转译不做类型检查。这里对 Snapshot 新增字段
// 做显式存在性断言，避免 v4.40 那种「测试通过但 fixture 缺字段」的漂移。
function assertSnapshotShape(s: Snapshot): void {
  const requiredLinks = ['mtu'] as const
  for (const l of s.links) {
    for (const k of requiredLinks) {
      if ((l as any)[k] === undefined) throw new Error(`fixture Link 缺少字段: ${k}`)
    }
  }
  for (const k of ['mode'] as const) {
    if ((s.core as any)[k] === undefined) throw new Error(`fixture Snapshot.core 缺少字段: ${k}`)
  }
  for (const k of ['edge', 'chrome', 'probed', 'probeFailed', 'originConfigured'] as const) {
    if ((s.extensions as any)[k] === undefined) throw new Error(`fixture extensions 缺少字段: ${k}`)
  }
}

console.log('\n[下载页] 任务 → 空状态 → 新任务')
const view = createDownloads()
assertSnapshotShape(snapshot([]))
// v4.81：下载页改为「列表 → 详情」，需先聚焦才显示详情（列表本身已由
// verify-ui-task-strip 覆盖），这里继续验证详情区与空态的互切。
app.setFocusTask('dl-old')
view.update(snapshot([dl('dl-old', 1000 * 1024 * 1024, 'active')]))
ok('阶段1 文件头显示任务名', view.el.querySelector('.file-head')!.visibleText.includes('dl-old.exe'))

app.setFocusTask('dl-old')
view.update(snapshot([dl('dl-old', 1024 * 1024 * 1024, 'complete')]))
// v4.27：完成后不再隐藏，而是保留任务卡供回看聚合统计
ok('阶段2 任务完成后仍显示统计卡', view.el.querySelector('.file-head')!.style.display !== 'none' && view.el.visibleText.includes('已完成'))
// 真正无任务时才隐藏
app.setFocusTask(null)
view.update(snapshot([]))
ok('阶段2b 无任何下载任务时显示空状态', view.el.querySelector('.file-head')!.style.display === 'none' && view.el.visibleText.includes('当前没有进行中的下载接管任务'))

app.setFocusTask('dl-new')
view.update(snapshot([dl('dl-new', 300 * 1024 * 1024, 'active')]))
const head = view.el.querySelector('.file-head')!
ok('阶段3 新任务文件头重新显示', head.style.display !== 'none' && head.visibleText.includes('dl-new.exe'))
ok('阶段3 内容区不再显示空状态提示', !view.el.visibleText.includes('当前没有进行中的下载接管任务'))
ok('阶段3 内容区含真实任务信息', view.el.visibleText.includes('dl-new.exe') || view.el.visibleText.includes('各链路贡献'))

console.log(`\nRESULT: ${pass} passed, ${fail} failed`)
if (fail > 0) process.exit(1)
