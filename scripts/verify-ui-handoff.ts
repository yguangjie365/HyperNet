/**
 * 接管下载速率回填回归（v4.26）。
 *
 * 场景：浏览器接管下载走 curl --interface 直连，不经 8080 代理，
 * 因此 tunnel.egress[].bytes_per_sec 全为 0；此时链路速率/聚合曲线
 * 必须由 download.list 的 per_egress_bytes 贡献回填，否则 UI 恒显示 0。
 *
 * 运行（从仓库根目录）：
 *   ESB=crates/hypernet-app/ui/node_modules/esbuild/bin/esbuild
 *   $ESB scripts/verify-ui-handoff.ts --bundle --platform=node --format=cjs \
 *     --outfile=/tmp/vh.cjs && node /tmp/vh.cjs
 */
import { createDataSource, demoLinks, type CoreStatusProbe } from '../crates/hypernet-app/ui/src/lib/datasource'
import type { Link } from '../crates/hypernet-app/ui/src/lib/types'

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

// Node 环境最小 shim：MockSource 用 window.setInterval/clearInterval 驱动 tick
;(globalThis as any).window = {
  setInterval: (fn: () => void) => (globalThis as any).setInterval(fn, 1e9),
  clearInterval: (id: any) => (globalThis as any).clearInterval(id),
}

const MB = 1024 * 1024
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

// ---- 场景 1：复刻截图（pycharm 任务 27.2MB/s，两条代理出口 bytes_per_sec 全为 0） ----
console.log('\n[1] 接管任务速率回填（代理为 0，任务 27.2MB/s）')
const links: Link[] = demoLinks()
const src = createDataSource(links, true, false)
const probe: CoreStatusProbe = {
  running: true,
  status: {
    protocol: 1,
    server_version: '0.1.0',
    mode: 'console',
    uptime_seconds: 120,
    sessions: 4,
    requests_handled: 40,
    adapters: 2,
  },
  tunnel: {
    running: true,
    tun_name: 'hypernet',
    if_index: null,
    tun2socks_pid: null,
    proxy_port: 8080,
    error: null,
    egress: [
      { if_index: 11, name: 'WLAN', ipv4: '192.168.1.2', busy: 0, consec_fail: 0, cooling: false, cooldown_left_ms: 0, bytes_per_sec: 0 },
      { if_index: 14, name: 'USB', ipv4: '10.44.148.209', busy: 0, consec_fail: 0, cooling: false, cooldown_left_ms: 0, bytes_per_sec: 0 },
    ],
  },
  downloads: [
    {
      task_id: 'dl-pycharm',
      state: 'running',
      downloaded: 1000 * MB,
      total: 1024 * MB,
      speed_bps: 27.2 * MB,
      path: 'C:/Users/BlueSky/Downloads/pycharm-2026.3.1.exe',
      error: null,
      filename: 'pycharm-2026.3.1.exe',
      url: 'https://cdn.jetbrains.com/pycharm-2026.3.1.exe',
      egress: ['192.168.1.2', '10.44.148.209'],
      per_egress_bytes: [
        ['192.168.1.2', 580 * MB],
        ['10.44.148.209', 420 * MB],
      ],
      chunks_total: 128,
      chunks_done: 125,
    },
  ],
}
src.applyCoreStatus(probe)
let s = src.snapshot()
const a = s.links.find((l) => l.id === 'a')!
const b = s.links.find((l) => l.id === 'b')!
ok('链路 a 速率来自接管贡献而非 0', a.speed > 0, `a.speed=${a.speed.toFixed(2)} MB/s`)
ok('链路 b 速率来自接管贡献而非 0', b.speed > 0, `b.speed=${b.speed.toFixed(2)} MB/s`)
ok('两出口速率之和≈任务速率', Math.abs(a.speed + b.speed - 27.2) < 0.5, `sum=${(a.speed + b.speed).toFixed(2)}`)
const task = s.tasks.find((t) => t.kind === 'download')! as import('../crates/hypernet-app/ui/src/lib/types').DownloadTask
ok('任务卡速率正确', Math.abs(task.speed - 27.2) < 0.1, `task.speed=${task.speed.toFixed(2)}`)
ok('任务卡含两条链路贡献', task.shares.length === 2, `shares=${task.shares.length}`)

// tick 后总速率应 > 0（旧代码为 0，曲线平坦）
// 通过订阅捕获一次 tick 后的快照：直接读 snapshot 引用（MockSource 原地更新）
;(src as any).tick()
s = src.snapshot()
ok('总速率 nonzero（吞吐曲线可绘制）', s.totalSpeed > 0, `totalSpeed=${s.totalSpeed.toFixed(2)} MB/s`)
ok('history.total 已写入非零值', s.history.total.some((v) => v > 0), `last=${s.history.total[s.history.total.length - 1]?.toFixed(2)}`)

// ---- 场景 2：任务完成 → 空状态 → 新任务，body 不丢 ----
console.log('\n[2] 空状态与新任务互切（progress 内容持续可更新）')
const src2 = createDataSource(demoLinks(), true, false)
src2.applyCoreStatus({
  ...probe,
  downloads: [{ ...probe.downloads![0], state: 'completed', downloaded: 1024 * MB }],
})
let s2 = src2.snapshot()
let t2 = s2.tasks.find((t) => t.kind === 'download') as import('../crates/hypernet-app/ui/src/lib/types').DownloadTask
ok('已完成任务状态为 complete', t2?.status === 'complete', `status=${t2?.status}`)
// 新任务到达
src2.applyCoreStatus({
  ...probe,
  downloads: [{ ...probe.downloads![0], task_id: 'dl-new', state: 'running', downloaded: 100 * MB }],
})
s2 = src2.snapshot()
const tNew = s2.tasks.find((t) => t.kind === 'download') as import('../crates/hypernet-app/ui/src/lib/types').DownloadTask
ok('新任务替换完成态任务', tNew?.id === 'dl-new' && tNew.status === 'active', `id=${tNew?.id} status=${tNew?.status}`)
ok('新任务进度正确', Math.abs(tNew.doneBytes - 100 * MB) < 1, `done=${(tNew.doneBytes / MB).toFixed(0)}MB`)

// ---- 场景 3：代理与接管双通路并存，速率必须相加（复审 N-12） ----
// 系统代理（浏览器走 8080）与 curl --interface 直连接管可同时占用同一出口，
// 字节不重叠。早期按「互斥」取 max() 会丢弃较小一路、低估聚合吞吐。
console.log('\n[3] 双通路并存：代理 10+5 MB/s 与接管 3+2 MB/s 应累加')
const src3 = createDataSource(demoLinks(), true, false)
src3.applyCoreStatus({
  ...probe,
  tunnel: {
    ...probe.tunnel!,
    egress: [
      { if_index: 11, name: 'WLAN', ipv4: '192.168.1.2', busy: 0, consec_fail: 0, cooling: false, cooldown_left_ms: 0, bytes_per_sec: 10 * MB },
      { if_index: 14, name: 'USB', ipv4: '10.44.148.209', busy: 0, consec_fail: 0, cooling: false, cooldown_left_ms: 0, bytes_per_sec: 5 * MB },
    ],
  },
  downloads: [
    {
      ...probe.downloads![0],
      task_id: 'dl-dual',
      downloaded: 100 * MB,
      speed_bps: 5 * MB,
      per_egress_bytes: [
        ['192.168.1.2', 60 * MB],
        ['10.44.148.209', 40 * MB],
      ],
    },
  ],
})
const s3 = src3.snapshot()
const a3 = s3.links.find((l) => l.id === 'a')!
const b3 = s3.links.find((l) => l.id === 'b')!
ok('链路 a = 代理 10 + 接管 3', Math.abs(a3.speed - 13) < 0.2, `a=${a3.speed.toFixed(2)}`)
ok('链路 b = 代理 5 + 接管 2', Math.abs(b3.speed - 7) < 0.2, `b=${b3.speed.toFixed(2)}`)
ok('总速率为累加 20（非 max 的 15）', Math.abs(a3.speed + b3.speed - 20) < 0.3, `sum=${(a3.speed + b3.speed).toFixed(2)}`)
src3.dispose()

src.dispose()
src2.dispose()
console.log(`\nRESULT: ${pass} passed, ${fail} failed`)
if (fail > 0) process.exit(1)
