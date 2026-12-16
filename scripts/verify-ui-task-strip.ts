/**
 * v4.81 UI 批注回归：
 *   B1 总览「活跃任务」不得出现已完成/失败/取消的下载任务
 *   B2 下载接管页提供任务条，已完成任务可点选回看（点击即切换聚焦）
 *   B3 链路详情只有一张网卡时，卡片不得被拉满整行
 *
 * 运行（从仓库根目录）：
 *   ESB=crates/hypernet-app/ui/node_modules/esbuild/bin/esbuild
 *   $ESB scripts/verify-ui-task-strip.ts --bundle --platform=node --format=cjs \
 *     --outfile=/tmp/vts.cjs && node /tmp/vts.cjs
 */
import './dom-shim'
import { createDownloads } from '../crates/hypernet-app/ui/src/views/downloads'
import { createOverview } from '../crates/hypernet-app/ui/src/views/overview'
import { createLinks } from '../crates/hypernet-app/ui/src/views/links'
import { app } from '../crates/hypernet-app/ui/src/lib/app'
import type { DownloadTask, Link, Snapshot } from '../crates/hypernet-app/ui/src/lib/types'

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

let pass = 0
let fail = 0
function ok(name: string, cond: boolean, detail = ''): void {
  if (cond) {
    pass++
    console.log(`  PASS ${name}${detail ? ' :: ' + detail : ''}`)
  } else {
    fail++
    console.log(`  FAIL ${name}${detail ? ' :: ' + detail : ''}`)
  }
}

const dl = (id: string, status: DownloadTask['status']): DownloadTask => ({
  kind: 'download',
  id,
  name: `${id}.exe`,
  ext: 'EXE',
  totalBytes: 1024 * 1024 * 1024,
  doneBytes: status === 'complete' ? 1024 * 1024 * 1024 : 512 * 1024 * 1024,
  speed: status === 'active' ? 27.2 : 0,
  status,
  savePath: 'D:\\Downloads',
  resumable: true,
  shares: [],
  chunks: [],
  streams: [],
})

// app.source 需要初始化才能测试「删除」按钮；shim 下 initTheme 等若报错则忽略。
try {
  app.init([], true, false)
} catch {
  /* shim 无完整 DOM，初始化副作用失败不影响断言 */
}

const link = (id: Link['id'], name: string): Link => ({
  id,
  name,
  kind: 'ETH',
  ifIndex: 15,
  guid: '',
  ipv4: '192.168.1.2',
  mtu: 1500,
  description: 'Realtek PCIe GbE Family Controller',
  up: true,
  enabled: true,
  speed: 0,
  latencyMs: null,
  lossPct: 0,
  totalBytes: 0,
  weight: 1,
})

const snapshot = (tasks: DownloadTask[], links: Link[]): Snapshot => ({
  links,
  tasks,
  rules: [],
  totalSpeed: 0,
  avgSpeed: 0,
  peakSpeed: 0,
  history: Object.fromEntries([
    ...links.map((l) => [l.id, [0, 0, 0] as number[]]),
    ['total', [0, 0, 0] as number[]],
  ]) as unknown as Snapshot['history'],
  todayBytes: 0,
  savedSeconds: 0,
  completedTasks: 0,
  todayAppBytes: 0,
  appConnections: 0,
  rulesHit: 0,
  accelSeconds: 0,
  core: {
    running: true,
    mode: 'console',
    entry: '系统代理',
    pipe: '',
    version: '0.1.0',
    tunnel: null,
    uptimeSeconds: 0,
    sessions: 0,
    requests: 0,
    adapters: 1,
  },
  extensions: { edge: true, chrome: true, probed: true, probeFailed: false, originConfigured: true },
})

const links1 = [link('a', 'LAN')]
const links2 = [link('a', 'LAN'), link('b', 'WLAN')]

console.log('\n[B1] 总览活跃任务只列进行中任务')
const overview = createOverview()
overview.update(snapshot([dl('dl-active', 'active'), dl('dl-done', 'complete')], links2))
const tasksWrap = overview.el.querySelector('.tasks')!
ok('已完成任务不进入总览', !tasksWrap.visibleText.includes('dl-done.exe'), tasksWrap.visibleText)
ok('进行中任务仍可见', tasksWrap.visibleText.includes('dl-active.exe'))

overview.update(snapshot([dl('dl-done', 'complete'), dl('dl-err', 'error')], links2))
ok(
  '只剩终态任务时显示空态说明',
  tasksWrap.visibleText.includes('暂无活跃任务') && !tasksWrap.visibleText.includes('dl-done.exe'),
  tasksWrap.visibleText,
)

console.log('\n[B2] 下载接管：列表 → 详情，批量/单条清除')
const downloads = createDownloads()
const listWrap = () => downloads.el.querySelector('.task-cards') as any
const head = () => downloads.el.querySelector('.file-head') as any

// 无聚焦 → 列表模式
downloads.update(snapshot([dl('dl-done', 'complete'), dl('dl-active', 'active')], links2))
ok('默认进入任务列表而非详情', head().style.display === 'none')
ok('列表含两条任务卡片', listWrap().children.length === 2, `children=${listWrap().children.length}`)
ok('列表统计含进行中/已完成', downloads.el.visibleText.includes('进行中 1') && downloads.el.visibleText.includes('已完成 1'))
ok('列表提供「清除已完成」', downloads.el.visibleText.includes('清除已完成'))
const doneCard = listWrap().children.find((c: any) => c.visibleText.includes('dl-done.exe'))
ok('已完成任务出现在列表', !!doneCard)
ok('终态卡有单条删除按钮', doneCard?.visibleText.includes('删除') === true)

// 点击终态卡的删除按钮：不应进入详情（stopPropagation）
doneCard?.children.find((c: any) => c.className?.includes('card-del'))?.dispatch('click')
ok('删除按钮不触发进入详情', app.focusedTaskId === null, String(app.focusedTaskId))

// 点击卡片本体 → 详情
doneCard?.dispatch('click')
ok('点击卡片进入详情', app.focusedTaskId === 'dl-done', String(app.focusedTaskId))
downloads.update(snapshot([dl('dl-done', 'complete'), dl('dl-active', 'active')], links2))
ok('详情显示被点任务', head().style.display !== 'none' && head().visibleText.includes('dl-done.exe'))
ok(
  '详情态隐藏任务列表',
  (downloads.el.querySelector('.task-list-view') as any).style.display === 'none',
)

// 返回列表
head().children.find((c: any) => c.visibleText?.includes('列表'))?.dispatch('click')
ok('返回按钮释放聚焦', app.focusedTaskId === null, String(app.focusedTaskId))

// 无终态任务时不出「清除已完成」
downloads.update(snapshot([dl('dl-active', 'active')], links2))
ok('无终态任务时隐藏批量清除', !downloads.el.visibleText.includes('清除已完成'))

// 空任务表：列表用空态占位
downloads.update(snapshot([], links2))
ok('空列表显示空态', listWrap().visibleText.includes('当前没有进行中的下载接管任务') || downloads.el.visibleText.includes('当前没有进行中的下载接管任务'))

console.log('\n[B3] 单网卡卡片不被拉满整行')
const linksView = createLinks()
linksView.update(snapshot([], links2))
ok(
  '两网卡沿用两列布局',
  !linksView.el.querySelector('.link-cards')!.className.includes('single'),
)
linksView.update(snapshot([], links1))
ok(
  '单网卡标记 single 以撑满整行',
  linksView.el.querySelector('.link-cards')!.className.includes('single'),
)

console.log(`\nRESULT: ${pass} passed, ${fail} failed`)
// app.init 会注册 interval/RAF，进程不会自然退出；断言结束即强制退出。
process.exit(fail > 0 ? 1 : 0)
