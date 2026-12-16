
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
/**
 * P2-10 接管失败回退路径验证（Node + 真实扩展编译产物）。
 *
 * 不依赖浏览器：mock Chrome Native Messaging / downloads / storage / cookies，
 * 直接加载 extension/js/service_worker.js，驱动一次完整失败接管：
 *   probeSize 成功 → takeOver 被 Core 拒绝（handoff_expired）
 *   → 扩展调用 chrome.downloads.download() 回退原生下载
 *   → 同 URL 的回退下载重入被放行（不死循环）。
 *
 * 用法：node scripts/verify-fallback.mjs
 * 前置：extension/js/ 为最新编译产物（用 tsc -p extension/tsconfig.build.json 生成）。
 */

const URL = "https://example.com/downloads/QiYouInstaller_7.4.1.exe";
const FILENAME = "QiYouInstaller_7.4.1.exe";

const bridgeCalls = [];
const downloadsCalls = [];
const diagEvents = [];
const suggestCalls = [];
let determiningCb = null;
let nativeReply = null;

// ---- mock Chrome API ----
const portListeners = { message: [], disconnect: [] };
const storage = { enabled: true, thresholdBytes: 1, diagnostics: [] };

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
        onDisconnect: {
          addListener(cb) {
            portListeners.disconnect.push(cb);
          },
        },
        postMessage(msg) {
          bridgeCalls.push(msg);
          // 同步投递回复（sendToBridge 在 postMessage 前已注册监听）。
          queueMicrotask(() => {
            for (const cb of portListeners.message) cb(nativeReply(msg));
          });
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
    search: async ({ id }) => [{ id, state: "in_progress", filename: FILENAME }],
    download(opts) {
      downloadsCalls.push(opts);
      return Promise.resolve(9001);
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
        if (Array.isArray(obj.diagnostics)) {
          diagEvents.push(...obj.diagnostics.map((d) => d.event));
        }
      },
      async remove(keys) {
        for (const k of keys) delete storage[k];
      },
    },
  },
  // M-03 起 SW 注册了 alarms.onAlarm（失败回退监控）；HN-NEW-04 后还会
  // create/clear 告警。本脚本只验证单次被拒回退，不触发 tick，故为静态桩。
  alarms: {
    async create() {},
    async clear() {},
    onAlarm: { addListener() {} },
  },
  action: { onClicked: { addListener() {} } },
};
Object.defineProperty(globalThis, "navigator", {
  value: { userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
  configurable: true,
});

nativeReply = (msg) => {
  if (msg.type === "probeSize") {
    return {
      type: "size",
      bytes: 110614056,
      finalUrl: URL,
      supportsRange: true,
      handoffToken: "h-verify-1",
    };
  }
  if (msg.type === "takeOver") {
    // 复现本次 Bridge 实机拒绝：Core 返回 handoff_expired。
    return {
      type: "rejected",
      code: "handoff_expired",
      reason: "接管令牌已过期或与 URL 不匹配，请重新探测",
    };
  }
  return { type: "rejected", reason: "unexpected" };
};

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function assert(cond, msg) {
  if (!cond) {
    console.error(`FAIL: ${msg}`);
    process.exitCode = 1;
    throw new Error(msg);
  }
  console.log(`PASS: ${msg}`);
}

// ---- 加载真实扩展产物 ----
await import("../extension/js/service_worker.js");
assert(typeof determiningCb === "function", "onDeterminingFilename 监听器已注册");

// 第一次下载：正常触发接管流程。
const item = { id: 1, url: URL, finalUrl: URL, filename: FILENAME, referrer: "", totalBytes: 110614056 };
determiningCb(item, () => suggestCalls.push(1));
await sleep(150);

assert(bridgeCalls.some((c) => c.type === "probeSize"), "已向 Bridge 发起 probeSize");
assert(bridgeCalls.some((c) => c.type === "takeOver"), "已向 Bridge 发起 takeOver");
const takeover = bridgeCalls.find((c) => c.type === "takeOver");
assert(typeof takeover.requestId === "string" && takeover.requestId.length > 0,
  `takeOver 携带 P2-08 请求 ID（${takeover.requestId}）`);
assert(downloadsCalls.length === 1, "takeOver 被拒后调用一次 chrome.downloads.download 回退");
assert(downloadsCalls[0].conflictAction === "uniquify", "回退下载用 uniquify 避免覆盖");
assert(downloadsCalls[0].url === URL, "回退下载 URL 与原始一致");
assert(diagEvents.includes("FALLBACK"), "诊断日志记录了 FALLBACK 事件");

// 第二次下载：同一 URL 的回退重入，必须放行浏览器原生路径（不再次接管、不重复回退）。
const reentry = { id: 2, url: URL, finalUrl: URL, filename: FILENAME, referrer: "", totalBytes: 110614056 };
determiningCb(reentry, () => suggestCalls.push(2));
await sleep(150);

assert(suggestCalls.includes(2), "回退下载重入时调用 suggest() 放行浏览器原生路径");
assert(bridgeCalls.filter((c) => c.type === "takeOver").length === 1, "回退重入不重复发起 takeOver");
assert(downloadsCalls.length === 1, "回退重入不产生第二次回退下载（无死循环）");

console.log("\n=== P2-10 回退路径验证全部通过 ===");
