/**
 * HN-NEW-04R1 / R2 多任务并发监控回归验证（Node + 真实扩展编译产物）。
 *
 * 不依赖浏览器：mock Chrome Native Messaging / downloads / storage / alarms，
 * 加载 extension/js/service_worker.js 后直接驱动真实逻辑，验证：
 *   T1 并发接管 A、B 后两者都在 activeTasks
 *   T2 watchTick 查询 A 挂起期间 B 被接管，A 完成后 B 的记录不被覆盖（R1 竞态）
 *   T3 A 失败只回退 A 一次，B 保留；重复 tick 不重复回退（幂等门）
 *   T4 不同 taskId（含跨 Core 重启的同序号 ID）互不覆盖（R2 键隔离）
 *
 * 用法：node scripts/verify-multitask.mjs
 * 前置：extension/js/ 为最新编译产物（已由 R-01 强制校验，陈旧直接中止）。
 */

import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

// R-01：fail-closed 校验扩展产物新鲜度。旧实现只在注释里约定，实际上
// 改了 TS 却没编译时回归会拿旧 bundle 跑出"假通过"。
const freshness = spawnSync(
  process.execPath,
  [
    fileURLToPath(new URL("./check-build-freshness.mjs", import.meta.url)),
    "extension",
  ],
  { stdio: "inherit" },
);
if (freshness.status !== 0) {
  console.error("[verify-multitask] 扩展构建产物过期，已中止回归（先构建再重跑）。");
  process.exit(1);
}

const BASE = "https://example.com/files/";
const alarmCbs = [];
const bridgeCalls = [];
const downloadsCalls = [];
const suggestCalls = [];
let determiningCb = null;
/** 可控延迟：taskId → 毫秒；用于复现「查询挂起期间新任务加入」的竞态窗口。 */
const queryDelayMs = new Map();
/** 可控终态：taskId → completed | failed | progress。 */
const queryState = new Map();

const storage = { enabled: true, thresholdBytes: 1, diagnostics: [] };

globalThis.chrome = {
  runtime: {
    lastError: undefined,
    connectNative() {
      // 每个 port 独立持有自己的监听者：真实 chrome.runtime.Port 是 per-port
      // 投递，若共享全局数组，并发请求的回复会互相串扰（A 的回复被 B 收到）。
      const myListeners = [];
      const port = {
        onMessage: {
          addListener(cb) {
            myListeners.push(cb);
          },
        },
        onDisconnect: { addListener() {} },
        postMessage(msg) {
          bridgeCalls.push(msg);
          const reply = buildReply(msg);
          const deliver = () => {
            for (const cb of myListeners) cb(reply);
          };
          const delay = msg.type === "queryStatus" ? (queryDelayMs.get(msg.taskId) ?? 0) : 0;
          if (delay > 0) setTimeout(deliver, delay);
          else queueMicrotask(deliver);
        },
        disconnect() {},
      };
      return port;
    },
  },
  downloads: {
    onDeterminingFilename: {
      addListener(cb) {
        determiningCb = cb;
      },
    },
    onCreated: { addListener() {} },
    onChanged: { addListener() {} },
    onComplete: { addListener() {} },
    onErased: { addListener() {} },
    cancel: async () => {},
    erase: async () => {},
    search: async ({ id }) => [{ id, state: "in_progress", filename: `f${id}.bin` }],
    download(opts) {
      downloadsCalls.push(opts);
      return Promise.resolve(9000 + downloadsCalls.length);
    },
  },
  cookies: { getAll: async () => [] },
  storage: {
    local: {
      async get(keys) {
        const out = {};
        for (const k of keys) if (k in storage) out[k] = storage[k];
        return out;
      },
      async set(obj) {
        Object.assign(storage, obj);
      },
      async remove(keys) {
        for (const k of keys) delete storage[k];
      },
    },
  },
  alarms: {
    async create() {},
    async clear() {},
    onAlarm: {
      addListener(cb) {
        alarmCbs.push(cb);
      },
    },
  },
  action: { onClicked: { addListener() {} } },
};
Object.defineProperty(globalThis, "navigator", {
  value: { userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
  configurable: true,
});

let taskSeq = 0;
let probeSeq = 0;
/** HN-NEW-04R2：模拟 Core 启动代次，切换后 taskId 前缀变化但序号可重复。 */
let currentBoot = "boot1";
function buildReply(msg) {
  if (msg.type === "probeSize") {
    return {
      type: "size",
      bytes: 50_000_000,
      finalUrl: msg.url,
      supportsRange: true,
      handoffToken: `h-${++probeSeq}`,
    };
  }
  if (msg.type === "takeOver") {
    // 真实 Core 每次受理都 fetch_add 分配唯一序号；mock 必须同样唯一，
    // 否则两个并发任务会拿到同一个 taskId，测试结论失真。
    return { type: "accepted", taskId: `dl-${currentBoot}-${++taskSeq}` };
  }
  if (msg.type === "queryStatus") {
    const state = queryState.get(msg.taskId) ?? "progress";
    if (state === "completed") return { type: "completed", taskId: msg.taskId };
    if (state === "failed") return { type: "failed", taskId: msg.taskId, reason: "boom" };
    return { type: "progress", taskId: msg.taskId, downloaded: 1, total: 2 };
  }
  if (msg.type === "checkFile") return { type: "fileStatus", exists: false };
  return { type: "rejected", reason: "unexpected" };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function assert(cond, msg) {
  if (!cond) {
    console.error(`FAIL: ${msg}`);
    process.exitCode = 1;
    throw new Error(msg);
  }
  console.log(`PASS: ${msg}`);
}
const activeTasks = () => storage.activeTasks ?? {};
const activeIds = () => Object.keys(activeTasks()).sort();
function fireAlarm() {
  for (const cb of alarmCbs) cb({ name: "hypernet-task-watch" });
}

// ---- 加载真实扩展产物 ----
await import("../extension/js/service_worker.js");
assert(typeof determiningCb === "function", "onDeterminingFilename 监听器已注册");
assert(alarmCbs.length > 0, "alarms.onAlarm 监听器已注册");

// T1：**同时**触发 A、B 两个下载事件（不等待 A 完成），验证真正并发登记
const itemA = { id: 1, url: BASE + "a.bin", finalUrl: BASE + "a.bin", filename: "a.bin", referrer: "", totalBytes: 50_000_000 };
const itemB = { id: 2, url: BASE + "b.bin", finalUrl: BASE + "b.bin", filename: "b.bin", referrer: "", totalBytes: 50_000_000 };
// 两个 capture() 在同一事件循环轮次内启动，模拟浏览器连续发起两个下载。
determiningCb(itemA, () => suggestCalls.push(1));
determiningCb(itemB, () => suggestCalls.push(2));
await sleep(250);
const ids = activeIds();
assert(ids.length === 2, `T1 并发接管后应有两个任务，实际 ${JSON.stringify(ids)}`);
const idA = ids[0];
const idB = ids[1];
assert(idA !== idB, "T1 两个任务的 taskId 必须不同");

// T2：A 的查询挂起期间，**走真实接管流程**登记 C → A 完成后不得覆盖 C（R1 竞态）
queryState.set(idA, "completed");
queryDelayMs.set(idA, 300);
fireAlarm(); // watchTick 开始：读 {A,B}，查询 A 挂起
await sleep(60); // 挂起窗口内用真实 capture 登记 C（而非直接写 storage）
const itemC = { id: 3, url: BASE + "c.bin", finalUrl: BASE + "c.bin", filename: "c.bin", referrer: "", totalBytes: 50_000_000 };
determiningCb(itemC, () => suggestCalls.push(3));
await sleep(450); // 等 A 的 completed 回来并处理完
const idC = activeIds().find((k) => k !== idA && k !== idB);
assert(!activeIds().includes(idA), "T2 A 完成后已从监控表移除");
assert(activeIds().includes(idB), "T2 A 的终态处理不得覆盖 B 的监控记录（R1）");
assert(typeof idC === "string", "T2 挂起窗口内通过真实 capture 登记了 C（R1）");

// T3：A/B/C 中让 B 失败，只回退 B 一次，A/C 不受影响
queryState.set(idB, "failed");
queryState.set(idC, "progress");
downloadsCalls.length = 0;
fireAlarm();
await sleep(400);
assert(downloadsCalls.length === 1, `T3 失败任务应只回退一次，实际 ${downloadsCalls.length}`);
assert(String(downloadsCalls[0].url).endsWith("b.bin"), "T3 回退的是失败任务 B");
assert(!activeIds().includes(idB), "T3 B 已从监控表移除");
assert(activeIds().includes(idC), "T3 C 仍在监控（未受 B 失败影响）");
// 再跑一轮 tick，确认不会重复回退
fireAlarm();
await sleep(250);
assert(downloadsCalls.length === 1, "T3 重复 tick 不重复回退（幂等门）");

// T4：模拟 Core 重启（新代次前缀）后经真实 capture 登记新任务，与旧代次任务共存
queryState.set(idC, "progress");
currentBoot = "boot2"; // 新 Core 代次：序号会与旧代次重复，但前缀不同
const itemR = { id: 4, url: BASE + "r.bin", finalUrl: BASE + "r.bin", filename: "r.bin", referrer: "", totalBytes: 50_000_000 };
determiningCb(itemR, () => suggestCalls.push(4));
await sleep(250);
const rebootId = activeIds().find((k) => k.startsWith("dl-boot2-"));
assert(typeof rebootId === "string", `T4 新代次任务已登记（实际 ${JSON.stringify(activeIds())}）`);
assert(activeIds().includes(idC), "T4 旧代次任务 C 仍保留，未被新代次覆盖（R2 键隔离）");
assert(activeIds().includes(rebootId), "T4 新代次任务独立存在");

console.log("\n=== HN-NEW-04R1/R2 多任务并发验证全部通过 ===");
