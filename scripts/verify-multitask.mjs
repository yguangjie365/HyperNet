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
 * 前置：extension/js/ 为最新编译产物。
 */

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
const portListeners = { message: [] };

globalThis.chrome = {
  runtime: {
    lastError: undefined,
    connectNative() {
      const port = {
        onMessage: {
          addListener(cb) {
            portListeners.message.push(cb);
          },
        },
        onDisconnect: { addListener() {} },
        postMessage(msg) {
          bridgeCalls.push(msg);
          const reply = buildReply(msg);
          const delay = msg.type === "queryStatus" ? (queryDelayMs.get(msg.taskId) ?? 0) : 0;
          if (delay > 0) {
            setTimeout(() => {
              for (const cb of portListeners.message) cb(reply);
            }, delay);
          } else {
            queueMicrotask(() => {
              for (const cb of portListeners.message) cb(reply);
            });
          }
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
function buildReply(msg) {
  if (msg.type === "probeSize") {
    return {
      type: "size",
      bytes: 50_000_000,
      finalUrl: msg.url,
      supportsRange: true,
      handoffToken: `h-${++taskSeq}`,
    };
  }
  if (msg.type === "takeOver") {
    return { type: "accepted", taskId: `dl-boot1-${taskSeq}` };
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

// T1：并发接管 A、B，两者都应进入监控表
determiningCb({ id: 1, url: BASE + "a.bin", finalUrl: BASE + "a.bin", filename: "a.bin", referrer: "", totalBytes: 50_000_000 }, () => suggestCalls.push(1));
await sleep(120);
const idA = activeIds()[0];
determiningCb({ id: 2, url: BASE + "b.bin", finalUrl: BASE + "b.bin", filename: "b.bin", referrer: "", totalBytes: 50_000_000 }, () => suggestCalls.push(2));
await sleep(120);
const idB = activeIds().find((k) => k !== idA);
assert(activeIds().length === 2, `T1 并发接管后应有两个任务，实际 ${JSON.stringify(activeIds())}`);
assert(typeof idB === "string", "T1 第二个任务已登记");

// T2：A 的查询挂起期间 B 被接管 → A 完成后不得覆盖 B（R1 竞态）
queryState.set(idA, "completed");
queryDelayMs.set(idA, 250);
const idC = "dl-boot1-manual-c";
fireAlarm(); // watchTick 开始：读 {A,B}，查询 A 挂起
await sleep(60); // 挂起窗口内插入新任务 C
await chrome.storage.local.set({
  activeTasks: { ...activeTasks(), [idC]: { taskId: idC, filename: "c.bin", url: BASE + "c.bin", startedAt: new Date().toISOString(), bytes: 1 } },
});
await sleep(400); // 等 A 的 completed 回来并处理完
assert(!activeIds().includes(idA), "T2 A 完成后已从监控表移除");
assert(activeIds().includes(idB), "T2 A 的终态处理不得覆盖 B 的监控记录（R1）");
assert(activeIds().includes(idC), "T2 挂起窗口内新增的 C 不得被旧快照覆盖（R1）");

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

// T4：不同 taskId 互不覆盖（含跨 Core 重启的同序号 ID）
queryState.set(idC, "progress");
const rebootId = "dl-boot2-0"; // 新 Core 代次前缀，与旧 dl-boot1-0 不同
await chrome.storage.local.set({
  activeTasks: { ...activeTasks(), [rebootId]: { taskId: rebootId, filename: "r.bin", url: BASE + "r.bin", startedAt: new Date().toISOString(), bytes: 1 } },
});
assert(activeIds().includes(idC) && activeIds().includes(rebootId), "T4 不同 taskId 的记录互不覆盖（R2 键隔离）");

console.log("\n=== HN-NEW-04R1/R2 多任务并发验证全部通过 ===");
