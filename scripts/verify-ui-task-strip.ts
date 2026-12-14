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

console.log('\n[B2] 下载接管页任务条')
const downloads = createDownloads()
downloads.update(snapshot([dl('dl-done', 'complete'), dl('dl-active', 'active')], links2))
const strip = downloads.el.querySelector('.task-strip') as any
ok('多任务时任务条可见', strip.style.display !== 'none')
ok('任务条含两条任务 + 清除按钮', strip.children.length === 3, `children=${strip.children.length}`)
ok('任务条保留「清除已完成」（原在总览）', strip.visibleText.includes('清除已完成'))
ok(
  '任务条标注终态',
  strip.visibleText.includes('已完成') && strip.visibleText.includes('进行中'),
  strip.visibleText,
)
// 点击已完成任务的卡片：应把聚焦切到该任务（详情跟随）。
const doneChip = strip.children.find((c: any) => c.visibleText.includes('dl-done.exe'))
doneChip?.dispatch('click')
ok('点击已完成任务卡片切换聚焦', app.focusedTaskId === 'dl-done', String(app.focusedTaskId))
downloads.update(snapshot([dl('dl-done', 'complete'), dl('dl-active', 'active')], links2))
ok(
  '详情跟随切换后的任务',
  downloads.el.querySelector('.file-head')!.visibleText.includes('dl-done.exe'),
)

app.setFocusTask(null)
downloads.update(snapshot([dl('dl-only', 'active')], links2))
ok('单任务时任务条隐藏', (downloads.el.querySelector('.task-strip') as any).style.display === 'none')

console.log('\n[B3] 单网卡卡片不被拉满整行')
const linksView = createLinks()
linksView.update(snapshot([], links2))
ok(
  '两网卡沿用两列布局',
  !linksView.el.querySelector('.link-cards')!.className.includes('single'),
)
linksView.update(snapshot([], links1))
ok(
  '单网卡标记 single 以限制宽度',
  linksView.el.querySelector('.link-cards')!.className.includes('single'),
)

console.log(`\nRESULT: ${pass} passed, ${fail} failed`)
if (fail > 0) process.exit(1)
