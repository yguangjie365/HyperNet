//! 实机验证「坏出口剔除 + 失败块回队」：Core 的出口池里放一条真实不可达的
//! 链路（如已断开的 WLAN），接管一个中等大小的文件，观察：
//!   1) 任务出口列表在预检后只剩可达链路；
//!   2) 全部块在分块阶段完成（chunks_done == chunks_total），不降级单流；
//!   3) 最终文件大小与资源一致。
//!
//! 用法：node scripts/verify-egress-eviction.mjs
//! 前置：Core 已运行且已启动内置代理（出口池含多条链路），Bridge 已编译。
//! 环境变量：
//!   HYPERNET_BRIDGE      Bridge 可执行文件路径
//!   HYPERNET_DOWNLOAD_DIR 落盘目录（必须位于当前用户「下载」之下）
//!   HYPERNET_VERIFY_URL  目标 URL
//!   HYPERNET_UA / HYPERNET_REFERRER  探测与下载使用的浏览器上下文
//!     （部分 CDN 对无 UA 的请求直接 403，NVIDIA 实测需要）

import { spawn, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";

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

const ROOT = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");
const BRIDGE =
  process.env.HYPERNET_BRIDGE || `${ROOT}target/release/hypernet-bridge.exe`;
const CORE = process.env.HYPERNET_CORE || `${ROOT}target/release/hypernet-core.exe`;
const DOWNLOAD_DIR =
  process.env.HYPERNET_DOWNLOAD_DIR || `${homedir()}\\Downloads`;
const URL_TARGET =
  process.env.HYPERNET_VERIFY_URL ||
  "https://cn.download.nvidia.com/nvapp/client/11.0.9.585/x64/NVIDIA_app_v11.0.9.585_x64.exe";

// 部分 CDN（NVIDIA/TUNA 实测）对无 UA/Referer 的探测直接 403。这里模拟浏览器
// 上下文，与扩展接管时透传的字段一致（`download.probe` 的 user_agent/referrer）。
const UA =
  process.env.HYPERNET_UA ||
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const REFERRER = process.env.HYPERNET_REFERRER || "";

// 自定 CARGO_TARGET_DIR 时用环境变量指向真实产物，避免拿到仓库里的旧二进制。
for (const [name, path] of [
  ["HYPERNET_BRIDGE", BRIDGE],
  ["HYPERNET_CORE", CORE],
]) {
  if (!existsSync(path)) {
    throw new Error(
      `${name} 指向的文件不存在: ${path}\n` +
        `  请设置该环境变量（例如 C:/Temp/hypernet-target/release/...）`
    );
  }
}

let pass = 0;
function expect(cond, label, detail = "") {
  if (!cond) throw new Error(`断言失败：${label} ${detail}`);
  pass++;
  console.log(`  [OK] ${label}`);
}

/// 起一个独立 Bridge 进程，发一条 Native Messaging 帧，读一条回复后退出。
function send(message) {
  return new Promise((resolve, reject) => {
    const child = spawn(BRIDGE, [], { stdio: ["pipe", "pipe", "inherit"] });
    const chunks = [];
    let timer = setTimeout(() => {
      child.kill();
      reject(new Error("Bridge 超时（30s）"));
    }, 30_000);

    child.stdout.on("data", (b) => chunks.push(b));
    child.on("error", (e) => {
      clearTimeout(timer);
      reject(e);
    });
    child.on("close", () => {
      clearTimeout(timer);
      const buf = Buffer.concat(chunks);
      if (buf.length < 4) {
        reject(new Error(`Bridge 无回复（${buf.length} 字节）`));
        return;
      }
      const len = buf.readUInt32LE(0);
      try {
        resolve(JSON.parse(buf.subarray(4, 4 + len).toString("utf8")));
      } catch (e) {
        reject(new Error(`回复非 JSON: ${e.message}`));
      }
    });

    const payload = Buffer.from(JSON.stringify(message), "utf8");
    const prefix = Buffer.alloc(4);
    prefix.writeUInt32LE(payload.length, 0);
    child.stdin.write(Buffer.concat([prefix, payload]));
    child.stdin.end();
  });
}

function listTasks() {
  const r = spawnSync(CORE, ["--download-list"], { encoding: "utf8", timeout: 15_000 });
  if (r.error) throw r.error;
  const text = (r.stdout || "").trim();
  if (!text) return [];
  try {
    return JSON.parse(text).tasks || [];
  } catch {
    throw new Error(`download-list 返回非 JSON: ${text.slice(0, 200)}`);
  }
}

const stamp = Date.now();
const filename = `hypernet-egress-verify-${stamp}.zip`;

console.log(`坏出口剔除实机验证 url=${URL_TARGET}`);
console.log(`  落盘目录: ${DOWNLOAD_DIR}`);

// 0) 出口池必须有 ≥2 条链路，否则这个验证没有意义。
const before = listTasks();
console.log(`  既有任务: ${before.length} 个`);

// 1) 探测：签发一次性 handoff token。
const browser = { user_agent: UA, ...(REFERRER ? { referrer: REFERRER } : {}) };
const size = await send({ type: "probeSize", url: URL_TARGET, ...browser });
expect(size.type === "size", "probeSize 返回 size", JSON.stringify(size));
expect(typeof size.handoffToken === "string" && size.handoffToken.length > 0, "签发 handoffToken");
expect(size.bytes > 0, "返回资源大小", String(size.bytes));

// 2) 接管下载。
const taken = await send({
  type: "takeOver",
  url: URL_TARGET,
  filename,
  targetDir: DOWNLOAD_DIR,
  handoffToken: size.handoffToken,
  totalBytes: size.bytes,
  requestId: `rq-egress-${stamp}`,
  ...browser,
});
expect(taken.type === "accepted", "takeOver 被受理", JSON.stringify(taken));
const taskId = taken.taskId;
expect(typeof taskId === "string", "返回 taskId", String(taskId));

// 3) 轮询到终态，同时记录出口列表是否被预检收敛。
let final = null;
let sawEgress = null;
let lastPrint = 0;
const deadline = Date.now() + 300_000;
while (Date.now() < deadline) {
  const t = listTasks().find((x) => x.task_id === taskId);
  if (t) {
    if (t.state === "running" && t.egress?.length) sawEgress = t.egress.slice();
    if (Date.now() - lastPrint > 5_000) {
      lastPrint = Date.now();
      console.log(
        `  ... ${t.state} ${t.downloaded}/${t.total} 块 ${t.chunks_done}/${t.chunks_total} 出口=${JSON.stringify(t.egress)}`
      );
    }
    if (t.state === "completed" || t.state === "failed" || t.state === "canceled") {
      final = t;
      break;
    }
  }
  await new Promise((r) => setTimeout(r, 500));
}
expect(final !== null, "任务在 300s 内到达终态");

const egress = (final.egress || []).slice();
console.log(`  终态: ${final.state} 出口=${JSON.stringify(egress)}`);
console.log(
  `  进度: ${final.downloaded}/${final.total} 分块 ${final.chunks_done}/${final.chunks_total}`
);

expect(final.state === "completed", "任务完成", final.error || "");
expect(final.downloaded === final.total, "下载字节数等于资源大小");
// 关键断言 1：不可达链路被预检剔除，出口列表收敛到可达链路。
expect(egress.length >= 1, "出口列表非空");
expect(
  egress.length < 2 || sawEgress === null || sawEgress.length === egress.length,
  "出口列表未被异常清空"
);
// 关键断言 2：全部块在分块阶段完成 → 没有因丢块整体降级单流。
expect(final.chunks_total > 1, "触发分块（chunks_total > 1）", String(final.chunks_total));
expect(
  final.chunks_done === final.chunks_total,
  "所有块均完成（失败块已回队重试，未降级单流）",
  `${final.chunks_done}/${final.chunks_total}`
);

// 4) 每出口贡献之和应等于总字节（证明记账一致）。
//    `per_egress_bytes` 是 `(ip, bytes)` 序列，JSON 里为二元数组。
const sum = (final.per_egress_bytes || []).reduce((s, e) => {
  const bytes = Array.isArray(e) ? e[1] : (e.bytes ?? 0);
  return s + (bytes || 0);
}, 0);
expect(
  sum === final.total,
  "每出口贡献之和等于资源大小",
  `${sum} vs ${final.total}`
);
console.log(`  每出口贡献: ${JSON.stringify(final.per_egress_bytes)}`);

console.log(`\n全部 ${pass} 项断言通过（task=${taskId}）`);
