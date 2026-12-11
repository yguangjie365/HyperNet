/**
 * 双网卡物理层聚合上限实测（无需 VPS / 无需管理员 / 不经 HyperNet）。
 *
 * 用 curl --interface 绑定不同物理网卡直连公共测速端点，测：
 *   - 单出口 A、单出口 B 的下载中位吞吐
 *   - 双出口并发的总吞吐
 *   - 聚合效率 η = 双 / (A + B) × 100%
 *
 * 这个 η 回答的是根本问题：两条出口是否真有独立容量、共享瓶颈在哪。
 * 若 η 远低于 100%，说明两网卡共享上游瓶颈，HyperNet 调度再优化也无用；
 * 若 η 接近 100%，说明物理层有独立容量，值得继续优化调度层。
 *
 * 运行：node scripts/physical-link-benchmark.mjs [--bytes 8388608] [--rounds 3]
 *
 * 注意：
 * - 必须 --noproxy '*' 绕过环境代理（否则 --interface 被代理劫持）；
 * - 公共端点可能限流，η 是保守估计；结论方向比绝对值更重要。
 */

import { spawnSync } from 'node:child_process';

const args = process.argv.slice(2);
function arg(name, def) {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : def;
}
const BYTES = Number(arg('bytes', '8388608'));
const ROUNDS = Number(arg('rounds', '3'));
const URL = `https://speed.cloudflare.com/__down?bytes=${BYTES}`;
const LINKS = [
  { name: 'LAN', ip: '192.168.1.2' },
  { name: 'WLAN', ip: '10.230.165.209' },
];

function measureOne(ip) {
  const r = spawnSync('curl', [
    '-s', '--noproxy', '*', '--interface', ip,
    '--max-time', '30', '-o', 'NUL',
    '-w', '%{http_code} %{size_download} %{time_total}', URL,
  ], { encoding: 'utf8' });
  if (r.status !== 0) throw new Error(`curl 失败: ${r.stderr?.trim()}`);
  const [code, size, time] = r.stdout.trim().split(/\s+/).map(Number);
  if (code !== 200) throw new Error(`HTTP ${code}`);
  if (size < BYTES * 0.9) throw new Error(`下载不完整: ${size}/${BYTES}`);
  return { bytes: size, secs: time, mbps: size / time / 1024 / 1024 };
}

import { spawn } from 'node:child_process';
function measureDualAsync() {
  return new Promise((resolve, reject) => {
    const t0 = Date.now();
    let done = 0, totalBytes = 0, failed = false;
    for (const l of LINKS) {
      const p = spawn('curl', [
        '-s', '--noproxy', '*', '--interface', l.ip,
        '--max-time', '30', '-o', 'NUL',
        '-w', '%{http_code} %{size_download}', URL,
      ]);
      let out = '';
      p.stdout.on('data', (d) => { out += d; });
      p.on('close', (code) => {
        if (code !== 0) { failed = true; }
        const [httpCode, size] = out.trim().split(/\s+/).map(Number);
        if (httpCode !== 200 || size < BYTES * 0.9) failed = true;
        totalBytes += size || 0;
        if (++done === LINKS.length) {
          const secs = (Date.now() - t0) / 1000;
          if (failed) reject(new Error(`双链路下载异常: ${out.trim()}`));
          else resolve({ bytes: totalBytes, secs, mbps: totalBytes / secs / 1024 / 1024 });
        }
      });
    }
  });
}

function median(v) {
  const s = [...v].sort((a, b) => a - b);
  const m = Math.floor(s.length / 2);
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
}

async function main() {
  console.log(`物理链路聚合基准 · ${BYTES / 1024 / 1024} MiB × ${ROUNDS} 轮`);
  console.log(`端点: ${URL}\n`);

  const results = {};
  for (const link of LINKS) {
    const rates = [];
    for (let i = 0; i < ROUNDS; i++) {
      try {
        const m = measureOne(link.ip);
        console.log(`  ${link.name} 轮${i + 1}: ${m.mbps.toFixed(2)} MiB/s (${m.secs.toFixed(2)}s)`);
        rates.push(m.mbps);
      } catch (e) { console.log(`  ${link.name} 轮${i + 1} 失败: ${e.message}`); }
    }
    results[link.name] = rates.length ? median(rates) : 0;
  }

  const dualRates = [];
  for (let i = 0; i < ROUNDS; i++) {
    try {
      const m = await measureDualAsync();
      console.log(`  双并发 轮${i + 1}: ${m.mbps.toFixed(2)} MiB/s (${m.secs.toFixed(2)}s)`);
      dualRates.push(m.mbps);
    } catch (e) { console.log(`  双并发 轮${i + 1} 失败: ${e.message}`); }
  }
  results.dual = dualRates.length ? median(dualRates) : 0;

  const sum = results.LAN + results.WLAN;
  const eta = sum > 0 ? (results.dual / sum) * 100 : 0;
  console.log(`\n中位吞吐: LAN ${results.LAN.toFixed(2)} · WLAN ${results.WLAN.toFixed(2)} · 双 ${results.dual.toFixed(2)} MiB/s`);
  console.log(`聚合效率 η = 双 / (LAN + WLAN) = ${eta.toFixed(1)}%`);
  console.log(eta >= 80
    ? '结论: 物理层有独立容量，聚合有效 —— 值得继续优化 HyperNet 调度层'
    : '结论: 物理层共享上游瓶颈或公共端点限速 —— 调度层优化收益有限，需先确认链路独立性');
}

main().catch((e) => { console.error(e); process.exit(1); });
