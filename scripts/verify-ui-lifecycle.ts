/**
 * UI 任务生命周期回归（v4.27）：
 *  1) 下载完成后可查看聚合统计（下载页选中最近完成任务，非空状态）
 *  2) 取消后任务不再复活：cancelledIds 与 canceled 状态双重过滤
 *  3) 真实任务列表清空后不退回演示卡（ubuntu ISO）
 *
 * 运行（仓库根目录）：
 *   ESB=crates/hypernet-app/ui/node_modules/esbuild/bin/esbuild
 *   $ESB scripts/verify-ui-lifecycle.ts --bundle --platform=node --format=cjs \
 *     --outfile=/tmp/vl.cjs && node /tmp/vl.cjs
 */
import './dom-shim'
import { createDataSource, demoLinks, type CoreStatusProbe } from '../crates/hypernet-app/ui/src/lib/datasource'
import { createDownloads } from '../crates/hypernet-app/ui/src/views/downloads'
import type { DownloadTask, Snapshot } from '../crates/hypernet-app/ui/src/lib/types'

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

const MB = 1024 * 1024
let pass = 0, fail = 0
function ok(name: string, cond: boolean, detail = ''): void {
  if (cond) { pass++; console.log(`  PASS ${name}${detail ? ' :: ' + detail : ''}`) }
  else { fail++; console.log(`  FAIL ${name}${detail ? ' :: ' + detail : ''}`) }
}

function task(id: string, state: string, done = 500 * MB): any {
  return {
    task_id: id, state, downloaded: done, total: 1024 * MB, speed_bps: 27 * MB,
    path: state === 'completed' ? 'C:/Downloads/x.exe' : null,
    error: null, filename: 'pycharm-2026.3.1.exe', url: 'https://cdn/x.exe',
    egress: ['192.168.1.2', '10.44.148.209'],
    per_egress_bytes: [['192.168.1.2', done * 0.58], ['10.44.148.209', done * 0.42]],
    chunks_total: 128, chunks_done: state === 'completed' ? 128 : 62,
  }
}
function probe(downloads: any[]): CoreStatusProbe {
  return {
    running: true,
    status: { protocol: 1, server_version: '0.1.0', mode: 'console', uptime_seconds: 1, sessions: 1, requests_handled: 1, adapters: 2 },
    tunnel: {
      running: true, tun_name: 'h', if_index: null, tun2socks_pid: null, proxy_port: 8080, error: null,
      egress: [
        { if_index: 11, name: 'WLAN', ipv4: '192.168.1.2', busy: 0, consec_fail: 0, cooling: false, cooldown_left_ms: 0, bytes_per_sec: 0 },
        { if_index: 14, name: 'USB', ipv4: '10.44.148.209', busy: 0, consec_fail: 0, cooling: false, cooldown_left_ms: 0, bytes_per_sec: 0 },
      ],
    },
    downloads,
  }
}

// DOM 视图辅助
const El = (globalThis as any).El
function snapshotOf(src: ReturnType<typeof createDataSource>): Snapshot {
  return (src as any).snapshot ? (src as any).snapshot() : src.snapshot()
}
function renderDownloads(s: Snapshot) {
  const view = createDownloads()
  view.update(s)
  return view
}

console.log('\n[1] 完成后仍可选中查看聚合统计')
const src1 = createDataSource(demoLinks(), true, false)
src1.applyCoreStatus(probe([task('dl-done', 'completed', 1024 * MB)]))
const s1 = src1.snapshot()
const doneTask = s1.tasks.find((t) => t.kind === 'download') as DownloadTask
ok('完成任务保留在快照中', doneTask?.status === 'complete', `status=${doneTask?.status}`)
ok('完成任务含两出口贡献', doneTask?.shares.length === 2, `shares=${doneTask?.shares.length}`)
ok('完成任务分块统计完整', doneTask?.chunks.length === 128 && doneTask.chunks.every((c) => c.status === 'done'), `chunks=${doneTask?.chunks.length}`)
const view1 = renderDownloads(s1)
ok('下载页显示已完成标识', view1.el.visibleText.includes('已完成'))
ok('下载页不显示空状态提示', !view1.el.visibleText.includes('当前没有进行中的下载接管任务'))

console.log('\n[2] 取消后任务不复活')
const src2 = createDataSource(demoLinks(), true, false)
src2.applyCoreStatus(probe([task('dl-1', 'running')]))
ok('阶段1 任务可见', src2.snapshot().tasks.some((t) => t.kind === 'download' && t.id === 'dl-1'))
src2.cancelDownload('dl-1')
ok('阶段2 取消后立即从 UI 移除', !src2.snapshot().tasks.some((t) => t.kind === 'download' && t.id === 'dl-1'))
// 模拟下一秒 core_probe：Core 仍返回该任务（running 或 canceled）
src2.applyCoreStatus(probe([task('dl-1', 'running')]))
ok('阶段3 probe 拉回 running 态也不复活', !src2.snapshot().tasks.some((t) => t.kind === 'download' && t.id === 'dl-1'))
src2.applyCoreStatus(probe([task('dl-1', 'canceled')]))
ok('阶段4 canceled 态不复活', !src2.snapshot().tasks.some((t) => t.kind === 'download' && t.id === 'dl-1'))
// 其他任务不受影响
src2.applyCoreStatus(probe([task('dl-1', 'canceled'), task('dl-2', 'running')]))
ok('阶段5 其他任务正常显示', src2.snapshot().tasks.some((t) => t.kind === 'download' && t.id === 'dl-2'))

console.log('\n[3] 真实任务清空后不退回演示卡')
const src3 = createDataSource(demoLinks(), true, false)
src3.applyCoreStatus(probe([task('dl-real', 'running')]))
ok('阶段1 真实任务可见', src3.snapshot().tasks.some((t) => t.id === 'dl-real'))
ok('阶段1 无演示 ISO', !src3.snapshot().tasks.some((t) => (t as DownloadTask).name?.includes('ubuntu')))
src3.applyCoreStatus(probe([]))
const s3 = src3.snapshot()
ok('阶段2 列表清空后无演示 ISO', !s3.tasks.some((t) => t.kind === 'download' && (t as DownloadTask).name.includes('ubuntu')))
ok('阶段2 列表清空后下载区为空', !s3.tasks.some((t) => t.kind === 'download'))

src1.dispose(); src2.dispose(); src3.dispose()
console.log(`\nRESULT: ${pass} passed, ${fail} failed`)
if (fail > 0) process.exit(1)
