/**
 * 应用加速页数据链路回归：验证 `app.stats` → applyCoreStatus → 规则/应用卡。
 *
 * 关键契约（本次实装的判定口径）：
 * - `proxied > 0` 才是真的被加速（速率非零、状态"加速中"）；
 * - `connections > 0 && proxied === 0` 说明进程在跑但直连（Steam/WeGame 的
 *   真实状态），速率必须显示 0，不能被演示数据或上游速率带偏；
 * - 进程不在统计里 = 未运行，连接数与速率都为 0；
 * - 同一 exe 的多进程（steam.exe / steamwebhelper 分开统计时）要合并。
 *
 * 运行（仓库根目录）：
 *   crates/hypernet-app/ui/node_modules/esbuild/bin/esbuild scripts/verify-ui-appstats.ts \
 *     --bundle --platform=node --format=cjs --outfile=/tmp/v.cjs && node /tmp/v.cjs
 */
import { createDataSource, demoLinks, type CoreStatusProbe } from '../crates/hypernet-app/ui/src/lib/datasource'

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

// Node 环境最小 shim：数据源用 window.setInterval 驱动 tick。
;(globalThis as any).window = {
  setInterval: (fn: () => void) => (globalThis as any).setInterval(fn, 1e9),
  clearInterval: (id: any) => (globalThis as any).clearInterval(id),
}

let pass = 0
let fail = 0
function ok(label: string, cond: boolean, detail = ''): void {
  if (cond) {
    pass++
    console.log(`  [OK] ${label}`)
  } else {
    fail++
    console.log(`  [FAIL] ${label} ${detail}`)
  }
}

const base = (apps: CoreStatusProbe['apps']): CoreStatusProbe => ({
  running: true,
  status: {
    protocol: 1,
    server_version: '0.1.0',
    mode: 'console',
    uptime_seconds: 100,
    sessions: 1,
    requests_handled: 10,
    adapters: 2,
  },
  tunnel: { running: true, tun_name: '', if_index: null, tun2socks_pid: null, proxy_port: 8080, error: null, egress: null },
  downloads: [],
  apps,
})

// 场景：Steam 在跑但直连（proxied=0）；curl 经代理（proxied>0）；
// WeGame 未运行（不在统计里）。
const src = createDataSource(demoLinks(), true, true)
src.applyCoreStatus(
  base({
    proxy_port: 8080,
    proxy_running: true,
    apps: [
      { pid: 100, exe: 'steam.exe', connections: 3, proxied: 0, proxied_bytes: 0, bytes_per_sec: 0 },
      { pid: 101, exe: 'steamwebhelper.exe', connections: 2, proxied: 0, proxied_bytes: 0, bytes_per_sec: 0 },
      { pid: 200, exe: 'curl.exe', connections: 2, proxied: 2, proxied_bytes: 24_000_000, bytes_per_sec: 1_100_000 },
    ],
  }),
)

const s = src.snapshot()
const steam = s.rules.find((r) => r.exe === 'steam.exe')!
const wegame = s.rules.find((r) => r.exe === 'wegame.exe')!

ok('Steam 被识别为运行中', steam.running === true)
ok('Steam 连接数来自真实统计', steam.connections === 3, String(steam.connections))
ok('Steam 未走代理（proxied=0）', (steam.proxied ?? 0) === 0)
ok('Steam 速率为 0（直连不应显示加速速率）', (steam.speed ?? 0) === 0)
ok('WeGame 未运行（不在统计里）', wegame.running === false, String(wegame.running))
ok('WeGame 连接数为 0', wegame.connections === 0, String(wegame.connections))
ok('规则表不含 Epic', s.rules.every((r) => r.exe !== 'epicgameslauncher.exe'))

const steamCard = s.tasks.find((t) => t.kind === 'app' && t.app === 'steam')
ok('Steam 卡存在', !!steamCard)
if (steamCard && steamCard.kind === 'app') {
  ok('Steam 卡连接数=3', steamCard.connections === 3, String(steamCard.connections))
  ok('Steam 卡命中规则=0（未走代理）', steamCard.rules === 0, String(steamCard.rules))
  ok('Steam 卡速率=0', steamCard.speed === 0, String(steamCard.speed))
}

// 场景：Steam 改走代理后，速率与命中规则应随之上来。
src.applyCoreStatus(
  base({
    proxy_port: 8080,
    proxy_running: true,
    apps: [
      { pid: 100, exe: 'steam.exe', connections: 4, proxied: 4, proxied_bytes: 8_000_000, bytes_per_sec: 2_097_152 },
    ],
  }),
)
const s2 = src.snapshot()
const steam2 = s2.rules.find((r) => r.exe === 'steam.exe')!
ok('走代理后 Steam 连接数=4', steam2.connections === 4, String(steam2.connections))
ok('走代理后 proxied=4', (steam2.proxied ?? 0) === 4)
ok('走代理后速率=2 MB/s', Math.abs((steam2.speed ?? 0) - 2) < 0.01, String(steam2.speed))
ok('经代理流量累加', s2.todayAppBytes === 8_000_000, String(s2.todayAppBytes))
ok('命中规则数=1', s2.rulesHit === 1, String(s2.rulesHit))

src.dispose()
console.log(`\n${pass} passed, ${fail} failed`)
if (fail > 0) process.exit(1)
