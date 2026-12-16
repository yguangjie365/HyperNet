/**
 * v4.65 E1/E2 严格互斥判定回归。
 *
 * 关键契约（纯函数 entryConflictFor）：
 * - 开启 E1 且 TUN 运行 → 必须先关 E2
 * - 开启 E2 且系统代理开着 → 必须先关 E1
 * - 关闭任一入口 → 无互斥动作
 * - 两个入口都未生效时，开哪一个都不需要预关
 *
 * 运行（仓库根目录）：
 *   crates/hypernet-app/ui/node_modules/esbuild/bin/esbuild scripts/verify-entry-exclusive.ts \
 *     --bundle --platform=node --format=cjs --outfile=/tmp/ve.cjs && node /tmp/ve.cjs
 */
import { entryConflictFor } from '../crates/hypernet-app/ui/src/lib/entry'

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
    console.log(`  [OK] ${name}${detail ? ' :: ' + detail : ''}`)
  } else {
    fail++
    console.log(`  [FAIL] ${name}${detail ? ' :: ' + detail : ''}`)
  }
}

console.log('\n[E1/E2 互斥]')
// 开 E1
ok('开 E1 遇 TUN 运行 → 先关 E2', entryConflictFor('proxy', true, true, false) === 'tun')
ok('开 E1 且 TUN 未运行 → 无预关', entryConflictFor('proxy', true, false, false) === null)
// 开 E2
ok('开 E2 遇系统代理开 → 先关 E1', entryConflictFor('tun', true, false, true) === 'proxy')
ok('开 E2 且系统代理关 → 无预关', entryConflictFor('tun', true, false, false) === null)
// 关闭入口不触发互斥
ok('关 E1 不做互斥（即使 TUN 运行）', entryConflictFor('proxy', false, true, true) === null)
ok('关 E2 不做互斥（即使系统代理开）', entryConflictFor('tun', false, true, true) === null)
// 两个已同时开（历史遗留态）时开启判定仍指向正确互斥对象
ok('遗留双开态下开 E1 → 仍先关 E2', entryConflictFor('proxy', true, true, true) === 'tun')
ok('遗留双开态下开 E2 → 仍先关 E1', entryConflictFor('tun', true, true, true) === 'proxy')

console.log(`\n${pass} passed, ${fail} failed`)
if (fail > 0) process.exit(1)
