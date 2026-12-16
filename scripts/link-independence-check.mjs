/**
 * 双网卡链路独立性诊断（无需 VPS / 无需管理员）。
 *
 * 聚合的前提是两条出口有独立容量、共享同一个测速目标时互不抢带宽。
 * 本脚本先诊断前提是否成立，再决定是否值得测 η：
 *   1. 两网卡能否访问同一组公共端点（可达性）
 *   2. 两网卡的公网出口 IP 是否相同（同 IP = 共享出口，聚合无意义）
 *   3. 单/双链路吞吐与聚合效率 η
 *
 * 运行：node scripts/link-independence-check.mjs
 */

import { spawn, spawnSync } from 'node:child_process';

import { spawnSync as _freshSync } from "node:child_process";
import { join as _freshJoin } from "node:path";
const _freshRes = _freshSync(
  process.execPath,
  [_freshJoin(process.cwd(), "scripts", "check-build-freshness.mjs")],
  { stdio: "inherit" },
);
if (_freshRes.status !== 0) {
  console.error("[verify] 构建产物过期，已中止回归：先构建 extension 与 ui 再重跑。");
  process.exit(1);
}

const LINKS = [
  { name: 'LAN', ip: '192.168.1.2' },
  { name: 'WLAN', ip: '10.230.165.209' },
];
const PROBES = [
  { name: 'CF测速', url: 'https://speed.cloudflare.com/__down?bytes=1048576', trace: 'https://www.cloudflare.com/cdn-cgi/trace' },
  { name: 'OVH', url: 'https://proof.ovh.net/files/1Mb.dat', trace: null },
];

function probe(ip, url) {
  const r = spawnSync('curl', ['-s', '--noproxy', '*', '--interface', ip,
    '--max-time', '8', '-o', 'NUL', '-w', '%{http_code}', url], { encoding: 'utf8' });
  return r.stdout.trim();
}
function trace(ip) {
  const r = spawnSync('curl', ['-s', '--noproxy', '*', '--interface', ip,
    '--max-time', '8', 'https://www.cloudflare.com/cdn-cgi/trace'], { encoding: 'utf8' });
  const m = r.stdout.match(/^ip=(\S+)/m);
  return m ? m[1] : '(不可达)';
}

console.log('=== 1. 端点可达性 ===');
for (const link of LINKS) {
  const cells = PROBES.map((p) => `${p.name}=${probe(link.ip, p.url)}`).join(' ');
  console.log(`  ${link.name.padEnd(5)} ${cells}`);
}

console.log('\n=== 2. 公网出口 IP ===');
const ips = {};
for (const link of LINKS) {
  ips[link.name] = trace(link.ip);
  console.log(`  ${link.name.padEnd(5)} ${ips[link.name]}`);
}
const same = ips.LAN === ips.WLAN && !ips.LAN.startsWith('(');
console.log(same ? '  → 两网卡共享同一公网出口，聚合无意义'
  : '  → 公网出口不同或其中一个不可达，见可达性结论');

console.log('\n=== 3. 结论 ===');
const wlanReachable = PROBES.every((p) => probe(LINKS[1].ip, p.url) === '200');
if (!wlanReachable) {
  console.log('  WLAN 只能访问部分端点（受限网络/白名单），无法与 LAN 对同一目标做公平聚合测试。');
  console.log('  → 当前环境不满足双独立出口前提，η 数字不可信，不建议据此判断调度层价值。');
} else if (same) {
  console.log('  双网卡共享公网出口 → η 必然低，与 HyperNet 调度无关。');
} else {
  console.log('  两出口独立可达，可继续跑 physical-link-benchmark.mjs 测 η。');
}
