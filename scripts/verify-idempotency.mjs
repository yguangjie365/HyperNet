//! P2-08 跨进程实机验证：通过真实 Bridge 原生消息通道（每次调用独立进程）
//! 验证同一 requestId 的重复 takeOver 只创建一个下载任务。
//!
//! 用法：node scripts/verify-idempotency.mjs
//! 前置：Core 已运行，且 target/debug/examples/send.exe 已编译。

import { spawnSync } from "node:child_process";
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
const SEND = `${ROOT}target/debug/examples/send.exe`;
const URL_TARGET = "https://www.python.org/robots.txt";
// N-27：不硬编码某台机器的用户目录，默认当前用户 Downloads，可用环境变量覆盖。
const DOWNLOAD_DIR =
  process.env.HYPERNET_DOWNLOAD_DIR || `${homedir()}\\Downloads`;

function send(message) {
  const r = spawnSync(SEND, [JSON.stringify(message)], {
    encoding: "utf8",
    timeout: 30_000,
  });
  if (r.error) throw r.error;
  const out = (r.stdout || "").trim();
  let reply;
  try {
    reply = JSON.parse(out);
  } catch {
    throw new Error(`send.exe 返回非 JSON: ${out} / stderr=${r.stderr || ""}`);
  }
  return reply;
}

function expect(cond, label, detail = "") {
  if (!cond) throw new Error(`断言失败：${label} ${detail}`);
  console.log(`  [OK] ${label}`);
}

const stamp = Date.now();
const rid = `rq-crossproc-${stamp}`;
const ridOther = `rq-crossproc-other-${stamp}`;
const filename = `hypernet-idempotency-${stamp}.txt`;

console.log(`P2-08 跨进程幂等验证 requestId=${rid}`);

// 1) 探测：Core 签发一次性 handoff token（15 秒有效）。
const size = send({ type: "probeSize", url: URL_TARGET });
expect(size.type === "size", "probeSize 返回 size", JSON.stringify(size));
expect(typeof size.handoffToken === "string", "签发 handoffToken");
expect(size.bytes > 0, "返回资源大小", String(size.bytes));

// 2) 首次 takeOver：创建任务。
const base = {
  type: "takeOver",
  url: URL_TARGET,
  filename,
  targetDir: DOWNLOAD_DIR,
  handoffToken: size.handoffToken,
  totalBytes: size.bytes,
};
const first = send({ ...base, requestId: rid });
expect(first.type === "accepted", "首次 takeOver 被受理", JSON.stringify(first));
expect(typeof first.taskId === "string" && first.taskId.length > 0, "返回 taskId");

// 3) 关键：换一个独立 Bridge 进程，用同一 requestId 与【已消费过的】token 重发。
//    幂等判定必须先于令牌消费，否则会被 handoff_expired 误拒。
const duplicate = send({ ...base, requestId: rid });
expect(duplicate.type === "accepted", "重复 takeOver 仍被受理（幂等先于令牌校验）", JSON.stringify(duplicate));
expect(duplicate.taskId === first.taskId, "重复请求命中同一任务", `${first.taskId} vs ${duplicate.taskId}`);

// 4) 既有任务可查询，且只产生一个任务。
const progress = send({ type: "queryStatus", taskId: first.taskId });
expect(progress.type === "progress", "既有任务可查询状态", JSON.stringify(progress));
expect(progress.taskId === first.taskId, "状态查询返回同一 taskId");

// 5) 对照：不同 requestId + 新 token 必须创建新任务（证明不是全局去重）。
const size2 = send({ type: "probeSize", url: URL_TARGET });
expect(size2.type === "size" && !!size2.handoffToken, "第二次探测签发新 token");
const other = send({
  ...base,
  handoffToken: size2.handoffToken,
  requestId: ridOther,
  filename: `hypernet-idempotency-other-${stamp}.txt`,
});
expect(other.type === "accepted", "不同 requestId 被受理", JSON.stringify(other));
expect(other.taskId !== first.taskId, "不同 requestId 创建新任务", `${first.taskId} vs ${other.taskId}`);
send({ type: "cancel", taskId: other.taskId });

console.log(`\n全部断言通过。首次任务=${first.taskId} 对照任务=${other.taskId}（已取消）`);
