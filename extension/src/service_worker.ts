/**
 * MV3 Service Worker：两阶段下载接管（借鉴 Plexo `background.ts`）。
 *
 * 主路径：onDeterminingFilename 挂起另存为 → Core Range 探测并签发一次性令牌
 *         → 阈值判定 → 取消浏览器副本并确认未完成 → erase → 带令牌 takeOver。
 * 关键纪律：**先确认 Core 能接住，再取消浏览器副本**，避免"取消后没人接"。
 *
 * 降级路径：无 onDeterminingFilename（Firefox）走 onCreated；Core 探测不可用
 *           时用浏览器 fetch HEAD；两者都拿不到大小时交给 onChanged 再试。
 */

import { Msg, NATIVE_HOST, diag, loadSettings, shouldTakeOver } from "./shared.js";

type ListenerRegistration<T> = { addListener(callback: T): void };

function safeListen<T>(
  registration: ListenerRegistration<T> | undefined,
  callback: T,
  label: string,
): void {
  if (!registration) {
    console.warn(`[HyperNet] ${label} unavailable; listener skipped`);
    return;
  }
  registration.addListener(callback);
}

interface PendingItem {
  url: string;
  filename: string;
  referrer: string;
}

interface BrowserCookie {
  name: string;
  value: string;
  domain: string;
  path: string;
  secure: boolean;
  hostOnly: boolean;
}

interface BrowserContext {
  cookies: BrowserCookie[];
  userAgent: string;
}

interface CoreProbe {
  bytes: number | null;
  supportsRange: boolean;
  finalUrl: string;
  handoffToken: string;
}

interface HeadProbe {
  bytes: number | null;
  finalUrl: string;
}

const pending = new Map<number, PendingItem>();
const decided = new Set<number>();
const inflight = new Set<number>();
const hasDetermining = typeof chrome.downloads.onDeterminingFilename !== "undefined";

/**
 * P2-08 请求 ID：每个下载项在首次 capture 时生成一次，后续 onCreated/onChanged
 * 重入或 reply 丢失重试都复用同一 ID，Core 据此保证只创建一个下载任务。
 */
const requestIds = new Map<number, string>();

function requestIdFor(id: number): string {
  const existing = requestIds.get(id);
  if (existing) return existing;
  const uuid =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID()
      : `rq-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  requestIds.set(id, uuid);
  return uuid;
}

/**
 * P2-10 回退标记：接管失败后由浏览器重新发起的下载，必须放行，
 * 否则会再次进入 capture → 再次失败 → 死循环。
 * 用 URL + 时间窗而非下载 id：download() 返回 id 前事件就可能到达。
 */
const fallbackUrls = new Map<string, number>();
const FALLBACK_WINDOW_MS = 60_000;

function markFallback(url: string): void {
  fallbackUrls.set(url, Date.now());
  if (fallbackUrls.size > 64) {
    const cutoff = Date.now() - FALLBACK_WINDOW_MS;
    for (const [key, at] of fallbackUrls) {
      if (at < cutoff) fallbackUrls.delete(key);
    }
  }
}

function consumeFallback(url: string): boolean {
  const at = fallbackUrls.get(url);
  if (at === undefined) return false;
  fallbackUrls.delete(url);
  return Date.now() - at < FALLBACK_WINDOW_MS;
}

/**
 * 收敛为下载目录下的安全基名。
 *
 * HN-02：`chrome.downloads.search()` 返回的 `filename` 是**绝对路径**，
 * 而 `downloads.download({filename})` 只接受 Downloads 目录下的相对路径；
 * 绝对路径（含盘符冒号）会被浏览器拒绝。Core 也只接受受控目录下的基名。
 * 因此接管、落盘检查与回退统一走这里，任何来源的文件名都先取 basename。
 */
function safeBasename(name: string): string {
  const base = name.split(/[\\/]/).pop() ?? "";
  return base.replace(/[<>:"|?*\\/\u0000-\u001f]/g, "_").trim().slice(0, 180);
}

/**
 * 接管失败且浏览器副本已取消/擦除时的最后手段：重新发起原生下载。
 * filename 统一收敛为相对基名，conflictAction=uniquify 避免覆盖既有文件。
 */
async function fallbackToBrowser(
  item: chrome.downloads.DownloadItem,
  url: string,
  filename: string,
  reason: string,
): Promise<void> {
  markFallback(url);
  try {
    // referrer 在部分 Chromium/Edge 版本的 downloads.download() 中不被接受
    // （空串或非法 URL 时报 "Unexpected property: 'referrer'"），会让回退下载
    // 也失败。回退的首要目标是保住文件，故不传 referrer。
    const newId = await chrome.downloads.download({
      url,
      filename: safeBasename(filename) || undefined,
      conflictAction: "uniquify",
    });
    await diag("FALLBACK", `id=${item.id} 接管失败(${reason})，已回退浏览器下载 id=${newId}`);
  } catch (error) {
    await diag("FALLBACK", `id=${item.id} 回退下载也失败(${reason})：${String(error)}`);
  }
}

/** 从 URL 推导文件名：仅作 Core 兜底前的二次保险，Bridge 侧另有同款清洗。 */
function filenameFromUrl(url: string): string {
  try {
    const path = new URL(url).pathname;
    const tail = decodeURIComponent(path.split("/").pop() ?? "");
    return safeBasename(tail);
  } catch {
    return "";
  }
}

/** 认证上下文：只采当前下载 URL 的 Cookie，跨 host 过滤在下载器侧再做一次。 */
async function browserContext(url: string): Promise<BrowserContext> {
  const userAgent = navigator.userAgent || "";
  try {
    const cookies = await chrome.cookies.getAll({ url });
    return {
      cookies: cookies.map((c) => ({
        name: c.name,
        value: c.value,
        domain: c.domain,
        path: c.path,
        secure: c.secure,
        hostOnly: c.hostOnly,
      })),
      userAgent,
    };
  } catch {
    return { cookies: [], userAgent };
  }
}

/** 浏览器侧 HEAD 兜底：Core/Bridge 不可用或探测失败时使用。 */
async function probeHeadBrowser(url: string): Promise<HeadProbe | null> {
  try {
    const response = await fetch(url, {
      method: "HEAD",
      redirect: "follow",
      credentials: "omit",
      cache: "no-store",
    });
    if (!response.ok) {
      await diag("HEAD", `HTTP ${response.status} — ${url}`);
      return null;
    }
    const raw = response.headers.get("content-length");
    const parsed = raw === null ? Number.NaN : Number(raw);
    return {
      bytes: Number.isFinite(parsed) && parsed > 0 ? parsed : null,
      finalUrl: response.url || url,
    };
  } catch (error) {
    await diag("HEAD", `异常 ${String(error)} — ${url}`);
    return null;
  }
}

/** Core 探测：GET Range 优先，同时拿到两阶段交接令牌。 */
async function probeByCore(
  url: string,
  referrer: string,
  ctx: BrowserContext,
): Promise<CoreProbe | null> {
  try {
    const reply = await sendToBridge({
      type: Msg.ProbeSize,
      url,
      referrer,
      cookies: ctx.cookies,
      userAgent: ctx.userAgent,
    });
    if (reply["type"] !== Msg.Size) {
      await diag("PROBE", `Core 拒绝：${String(reply["reason"] ?? "未知原因")}`);
      return null;
    }
    const rawBytes = reply["bytes"];
    const rawFinal = reply["finalUrl"];
    const rawToken = reply["handoffToken"];
    return {
      bytes: typeof rawBytes === "number" && rawBytes > 0 ? rawBytes : null,
      supportsRange: reply["supportsRange"] === true,
      finalUrl: typeof rawFinal === "string" && rawFinal ? rawFinal : url,
      handoffToken: typeof rawToken === "string" ? rawToken : "",
    };
  } catch (error) {
    await diag("PROBE", `Core 不可用，降级浏览器 HEAD：${String(error)}`);
    return null;
  }
}

/** Native Host 单次往返上限（v4.82 R4-16）：Core 挂起时不至于永不 settle。 */
const BRIDGE_TIMEOUT_MS = 30_000;

/** 每次 Native Host 连接都是短生命周期：发一条消息即断开。 */
function sendToBridge(message: Record<string, unknown>): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const port = chrome.runtime.connectNative(NATIVE_HOST);
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      try {
        port.disconnect();
      } catch {
        /* 已断开 */
      }
      reject(new Error(`bridge 响应超时（${BRIDGE_TIMEOUT_MS / 1000}s）`));
    }, BRIDGE_TIMEOUT_MS);
    const done = (fn: () => void): void => {
      clearTimeout(timer);
      fn();
    };

    port.onMessage.addListener((reply) => {
      if (settled) return;
      settled = true;
      done(() => resolve(reply as Record<string, unknown>));
      port.disconnect();
    });

    port.onDisconnect.addListener(() => {
      if (settled) return;
      settled = true;
      done(() =>
        reject(new Error(chrome.runtime.lastError?.message ?? "native host disconnected")),
      );
    });

    port.postMessage(message);
  });
}

/**
 * M-03：接管受理后的终态监控。
 *
 * Bridge 对 queryStatus 已按 Core state 映射 completed/failed；这里用
 * chrome.alarms 周期查询（MV3 SW 空闲会被回收，setInterval 不可靠）。
 * 终态移除对应任务并停表；失败时回退浏览器原生下载，兑现"文件不丢"。
 *
 * HN-NEW-04：Core 支持多任务并发，扩展也必须按 taskId 分别记账。
 * 旧实现只存单个 `activeTask`，第二个被接管的下载会覆盖第一个的监控记录，
 * 导致先受理的任务失败后失去回退、文件静默丢失。
 */
const TASK_WATCH_ALARM = "hypernet-task-watch";
const ACTIVE_TASKS_KEY = "activeTasks";
const LEGACY_ACTIVE_TASK_KEY = "activeTask";
// Chrome 对 alarms 周期有最小节流（未打包扩展约 30s），取 0.5 分钟以确保可靠注册。
// 接管后失败的回退不需要秒级响应——30s 内回退浏览器远好于文件静默丢失。
const TASK_WATCH_INTERVAL_MIN = 0.5;

interface ActiveTask {
  taskId: string;
  filename: string;
  url: string;
  startedAt?: string;
  bytes?: number | null;
}

/**
 * HN-NEW-09：周期报警器**常驻**，不再随任务表清空而拆除。
 *
 * 原实现两处 `disarmTaskWatch`（watchTick 发现空表时）与 capture 的
 * `armTaskWatch` 是两条独立异步流程：空表快照下发的 clear 可能落在
 * 新任务 create 之后，导致「任务在表内但周期监控已停」，失败无法回退。
 * 现在始终保留 alarm，空表时 tick 直接返回——代价仅每 30 秒一次 storage 读。
 */
async function armTaskWatch(): Promise<void> {
  await chrome.alarms.create(TASK_WATCH_ALARM, {
    delayInMinutes: TASK_WATCH_INTERVAL_MIN,
    periodInMinutes: TASK_WATCH_INTERVAL_MIN,
  });
}

/** 纯读取任务表——**不得在此写入**（HN-NEW-08：迁移会绕过串行锁）。 */
async function readTasksOnly(): Promise<Record<string, ActiveTask>> {
  const values = await chrome.storage.local.get([ACTIVE_TASKS_KEY]);
  return { ...((values[ACTIVE_TASKS_KEY] ?? {}) as Record<string, ActiveTask>) };
}

async function writeTasksOnly(map: Record<string, ActiveTask>): Promise<void> {
  if (Object.keys(map).length === 0) {
    await chrome.storage.local.remove([ACTIVE_TASKS_KEY]);
  } else {
    await chrome.storage.local.set({ [ACTIVE_TASKS_KEY]: map });
  }
}

/**
 * HN-NEW-08：旧版单任务键迁移**必须在串行锁内执行**。
 *
 * 原实现把迁移写操作放在读取函数里，而读取函数也被锁外的 watchTick 调用，
 * 迁移时的 `set(activeTasks)` 会绕过 taskWriteChain，与 upsert 交错覆盖新任务。
 * 现在迁移是独立的锁内操作，读函数保持只读。
 */
async function migrateLegacyInLock(): Promise<void> {
  const values = await chrome.storage.local.get([LEGACY_ACTIVE_TASK_KEY]);
  const legacy = values[LEGACY_ACTIVE_TASK_KEY] as ActiveTask | undefined;
  if (!legacy?.taskId) return;
  const map = await readTasksOnly();
  // 旧版本升级上来的在途任务：并入多任务表，避免失去监控。
  map[legacy.taskId] = legacy;
  await chrome.storage.local.remove([LEGACY_ACTIVE_TASK_KEY]);
  await writeTasksOnly(map);
}

/**
 * HN-NEW-04R1：所有 activeTasks 修改串行执行。
 *
 * 原实现是「整表读 → await 查询 → 整表写回」。异步在 await 处让出执行权后，
 * capture(B) 可能已把 B 写入存储，而 watchTick 随后用旧快照整表覆盖，
 * 导致 B 的监控记录丢失（文件失败后无人回退）。这里用单条 Promise 链
 * 串行化所有写入，并在每次修改时重新读取最新状态，只动目标任务。
 */
let taskWriteChain: Promise<unknown> = Promise.resolve();

function withTaskLock<T>(fn: () => Promise<T>): Promise<T> {
  const run = (): Promise<T> => fn();
  const next = taskWriteChain.then(run, run);
  // 前一次失败不阻塞后续操作。
  taskWriteChain = next.then(
    () => undefined,
    () => undefined,
  );
  return next;
}

/** 锁内读最新表 → 应用 mutator → 写回。mutator 只应改动目标任务。 */
async function mutateTasks(mutator: (map: Record<string, ActiveTask>) => void): Promise<void> {
  await withTaskLock(async () => {
    // 迁移必须先于本次修改完成，否则旧版任务会被写回覆盖掉。
    await migrateLegacyInLock();
    const map = await readTasksOnly();
    mutator(map);
    await writeTasksOnly(map);
  });
}

async function upsertActiveTask(task: ActiveTask): Promise<void> {
  await mutateTasks((map) => {
    map[task.taskId] = task;
  });
}

/**
 * 原子移除单个任务，返回「本次是否真的删掉了」。
 * 作为终态处理的幂等门：并发 tick 或重复触发时只有一次能返回 true，
 * 避免同一任务被回退两次。
 */
async function takeActiveTask(taskId: string): Promise<boolean> {
  let removed = false;
  await withTaskLock(async () => {
    await migrateLegacyInLock();
    const map = await readTasksOnly();
    if (map[taskId]) {
      delete map[taskId];
      await writeTasksOnly(map);
      removed = true;
    }
  });
  return removed;
}

/** 读取当前监控表快照；若存在旧版单任务键，先经锁内迁移再读。 */
async function readActiveTasks(): Promise<Record<string, ActiveTask>> {
  const legacy = await chrome.storage.local.get([LEGACY_ACTIVE_TASK_KEY]);
  if (legacy[LEGACY_ACTIVE_TASK_KEY]) {
    // 迁移走串行锁，避免与 capture 的 upsert 交错（HN-NEW-08）。
    await withTaskLock(migrateLegacyInLock);
  }
  return readTasksOnly();
}

/**
 * v4.56 R-06：Core 重启会丢失内存任务表，queryStatus 的 task_not_found 会被
 * Bridge 映射成 failed。若任务其实在重启前已完成，直接回退会对已落盘文件
 * 再发起一次浏览器下载（uniquify 成副本）。回退前用 Bridge 只读查询文件
 * 状态，并用 startedAt 限定时间窗，避免命中无关的旧同名文件。
 */
async function alreadyLanded(
  filename: string,
  startedAt?: string,
  expectedBytes?: number | null,
): Promise<boolean> {
  if (!filename) return false;
  try {
    const reply = await sendToBridge({ type: Msg.CheckFile, filename });
    if (reply.type !== Msg.FileStatus || reply["exists"] !== true) return false;
    const modifiedMs = Number(reply["modifiedMs"] ?? 0);
    const since = startedAt ? Date.parse(startedAt) - 60_000 : 0;
    if (!Number.isFinite(modifiedMs) || modifiedMs < since) return false;
    // HN-05：已知预期大小时必须精确匹配。仅靠文件名 + 时间窗无法证明文件
    // 属于当前任务；同名旧文件恰好落在窗口内会让我们跳过必要的回退。
    const size = Number(reply["size"] ?? NaN);
    if (typeof expectedBytes === "number" && expectedBytes > 0) {
      if (!Number.isFinite(size) || size !== expectedBytes) return false;
    }
    return true;
  } catch (error) {
    await diag("WATCH", `落盘检查暂不可用，按原逻辑回退：${String(error)}`);
    return false;
  }
}

async function watchTick(): Promise<void> {
  const tasks = await readActiveTasks();
  const entries = Object.values(tasks).filter((t) => t && t.taskId);
  if (entries.length === 0) {
    // HN-NEW-09：报警器常驻，空表直接返回，不清 alarm（见 armTaskWatch 注释）。
    return;
  }
  // 串行查询，避免一次 tick 打爆 Bridge；每个任务独立处理终态。
  // 注意：这里**不持有整表快照回写**——终态一律走 takeActiveTask 原子删单键，
  // 期间新接管的任务不会被这份旧快照覆盖（HN-NEW-04R1）。
  for (const task of entries) {
    try {
      const reply = await sendToBridge({ type: Msg.QueryStatus, taskId: task.taskId });
      if (reply.type === Msg.Completed) {
        await takeActiveTask(task.taskId);
        await diag("WATCH", `task=${task.taskId} 完成`);
      } else if (reply.type === Msg.Failed) {
        // 受理后失败：浏览器副本已取消，必须回退原生下载，否则文件丢失。
        // 先原子摘除；拿不到即说明已被其它 tick/流程处理过，跳过以免重复回退。
        const owned = await takeActiveTask(task.taskId);
        if (!owned) {
          await diag("WATCH", `task=${task.taskId} 已被其它流程处理，跳过重复回退`);
          continue;
        }
        await diag("WATCH", `task=${task.taskId} 失败，回退浏览器：${reply.reason ?? "?"}`);
        // R-06：Core 重启后任务表丢失会伪装成失败；先确认文件没落盘再回退。
        if (await alreadyLanded(task.filename, task.startedAt, task.bytes)) {
          await diag("WATCH", `task=${task.taskId} 失败响应但文件已落盘（Core 重启），跳过回退避免重复下载`);
          continue;
        }
        const stub = { id: -1, url: task.url, finalUrl: task.url, filename: task.filename } as
          chrome.downloads.DownloadItem;
        await fallbackToBrowser(stub, task.url, task.filename, String(reply.reason ?? "任务失败"));
      }
      // progress：保留该任务记录，下一 tick 继续。
    } catch (error) {
      // Bridge 暂不可用不视为失败（可能 Core 重启中）；保留任务下轮再查。
      await diag("WATCH", `task=${task.taskId} 查询暂不可用：${String(error)}`);
    }
  }
  // 任务表可能已空，但报警器常驻（HN-NEW-09），不在此拆除。
}

safeListen(chrome.alarms.onAlarm, (alarm) => {
  if (alarm.name === TASK_WATCH_ALARM) void watchTick();
}, "alarms.onAlarm");

// HN-NEW-09：SW 每次唤醒都会执行顶层代码，ensure 常驻报警器存在（create 幂等）。
// 空表 tick 只做一次 storage 读即返回，开销可忽略；换取永不停摆的失败回退监控。
void armTaskWatch();

/**
 * 接管全流程。返回 true 表示浏览器副本已被取消且 Core 已受理；
 * 返回 false 表示放行浏览器原生下载（调用方据此调用 suggest()）。
 */
async function capture(item: chrome.downloads.DownloadItem): Promise<boolean> {
  if (inflight.has(item.id) || decided.has(item.id)) return false;
  inflight.add(item.id);
  try {
    const url = item.finalUrl || item.url;
    if (consumeFallback(url)) {
      await diag("FALLBACK", `id=${item.id} 回退下载重入，放行浏览器原生路径`);
      return false;
    }
    if (!/^https?:\/\//i.test(url)) {
      await diag("CAPTURE", `id=${item.id} 非 HTTP(S)，放行`);
      return false;
    }

    let filename = safeBasename(item.filename || "");
    if (!filename) {
      const [latest] = await chrome.downloads.search({ id: item.id }).catch(() => []);
      filename = safeBasename(latest?.filename || "") || filenameFromUrl(url);
    }

    const ctx = await browserContext(url);
    const core = await probeByCore(url, item.referrer ?? "", ctx);
    let bytes = core?.bytes ?? null;
    let handoffToken = core?.handoffToken ?? "";
    let finalUrl = core?.finalUrl ?? url;
    if (bytes === null) {
      const head = await probeHeadBrowser(url);
      bytes = head?.bytes ?? (item.totalBytes && item.totalBytes > 0 ? item.totalBytes : null);
      finalUrl = head?.finalUrl ?? finalUrl;
    }
    if (bytes === null) {
      await diag("CAPTURE", `id=${item.id} 无法确定大小，放行`);
      return false;
    }
    if (decided.has(item.id)) return false;
    decided.add(item.id);

    const settings = await loadSettings();
    const takeOver = settings.enabled && shouldTakeOver(bytes, settings.thresholdBytes);
    await diag(
      "DECIDE",
      `id=${item.id} bytes=${bytes} threshold=${settings.thresholdBytes} token=${handoffToken ? "yes" : "no"} → ${takeOver ? "接管" : "放行"}`,
    );
    if (!takeOver) return false;

    // 安全闸：两阶段交接的前提是 Core 探测成功（拿到令牌）。Core 不可用时
    // 绝不能取消原生下载——否则 Bridge 发送必然失败、回退又可能失败，
    // 用户的下载就彻底丢了。探测失败一律放行浏览器原生路径。
    if (!handoffToken) {
      await diag(
        "GUARD",
        `id=${item.id} Core 探测失败无令牌，放行浏览器原生下载（避免取消后丢失）`,
      );
      return false;
    }

    // 两阶段交接：Core 已探测成功（令牌存在）才先取消浏览器副本。
    try {
      await chrome.downloads.cancel(item.id);
      await diag("CANCEL", `id=${item.id} 原生下载已取消`);
    } catch (error) {
      await diag("CANCEL", `id=${item.id} 取消失败：${String(error)}`);
      return false;
    }
    const [after] = await chrome.downloads.search({ id: item.id }).catch(() => []);
    if (after?.state === "complete") {
      await diag("CANCEL", `id=${item.id} 浏览器已完成，放弃接管以免重复落盘`);
      return false;
    }
    try {
      await chrome.downloads.erase({ id: item.id });
    } catch (error) {
      await diag("ERASE", `id=${item.id} 清理记录失败（不阻断）：${String(error)}`);
    }

    try {
      const reply = await sendToBridge({
        type: Msg.TakeOver,
        url,
        finalUrl,
        filename,
        referrer: item.referrer ?? "",
        totalBytes: bytes,
        handoffToken,
        requestId: requestIdFor(item.id),
        cookies: ctx.cookies,
        userAgent: ctx.userAgent,
      });
      if (reply["type"] === Msg.Accepted && typeof reply["taskId"] === "string") {
        // HN-NEW-04：按 taskId 分别登记，多个并发接管互不覆盖。
        // HN-NEW-04R1：走串行队列内的原子 upsert，不整表覆盖。
        await upsertActiveTask({
          taskId: reply["taskId"],
          filename,
          url,
          startedAt: new Date().toISOString(),
          // HN-05：记录预期大小，Core 重启后用它验证落盘文件确属本任务。
          bytes,
        });
        await diag("BRIDGE", `id=${item.id} 接管成功 task=${reply["taskId"]}`);
        // M-03：受理后必须持续监控 Core 任务至终态。浏览器原生副本已取消，
        // 若受理后 Core 失败且不回退，文件会静默丢失。用 alarms 周期性查询
        // （SW 可能被回收，setInterval 不可靠）；每次查询 Bridge 会按 state
        // 映射 progress/completed/failed（见 bridge downstream）。
        await armTaskWatch();
        return true;
      }
      const reason = String(reply["reason"] ?? "未知原因");
      await diag("BRIDGE", `id=${item.id} 被拒绝：${reason}`);
      await fallbackToBrowser(item, url, filename, reason);
      return true;
    } catch (error) {
      await diag("BRIDGE", `id=${item.id} 发送失败：${String(error)}`);
      console.warn("[HyperNet] native host unavailable:", error);
      await fallbackToBrowser(item, url, filename, String(error));
      return true;
    }
  } finally {
    inflight.delete(item.id);
  }
}

function toPending(item: chrome.downloads.DownloadItem): PendingItem {
  return {
    url: item.url,
    filename: item.filename,
    referrer: item.referrer ?? "",
  };
}

// Chromium：挂起另存为对话框，直到 Core 探测+阈值判定完成。
safeListen(
  chrome.downloads.onDeterminingFilename,
  (item, suggest) => {
    void diag(
      "CREATED",
      `id=${item.id} url=${item.finalUrl || item.url} total=${item.totalBytes ?? "unknown"}`,
    );
    // v4.82（R4-07）：原实现只有 .then 没有 .catch。capture 内部一旦抛出
    // （storage.get 拒绝、消息端口异常等），Promise reject 无人处理且
    // suggest() 永不执行，浏览器下载项停在 determining 状态。
    void capture(item)
      .then((taken) => {
        if (!taken) suggest();
      })
      .catch((err) => {
        void diag("CAPTURE", `capture 异常，回退浏览器下载: ${String(err)}`);
        try {
          suggest();
        } catch {
          /* suggest 已失效（页面/项已消失） */
        }
      });
    return true;
  },
  "downloads.onDeterminingFilename",
);

// Firefox / 旧版 Chromium 降级路径。
safeListen(
  chrome.downloads.onCreated,
  (item: chrome.downloads.DownloadItem) => {
    if (hasDetermining) return;
    void diag("CREATED", `id=${item.id} url=${item.url} total=${item.totalBytes ?? "unknown"}`);
    pending.set(item.id, toPending(item));
    void capture(item).catch((err) => {
      void diag("CAPTURE", `onCreated capture 异常，放行浏览器下载: ${String(err)}`);
    });
  },
  "downloads.onCreated",
);

safeListen(
  chrome.downloads.onChanged,
  (delta: chrome.downloads.DownloadDelta) => {
    const current = delta.totalBytes?.current;
    if (current === undefined || current <= 0) return;
    const cached = pending.get(delta.id);
    if (!cached) return;
    void diag("CHANGED", `id=${delta.id} totalBytes=${current}`);
    void capture({
      id: delta.id,
      url: cached.url,
      filename: cached.filename,
      referrer: cached.referrer,
      totalBytes: current,
    });
  },
  "downloads.onChanged",
);

safeListen(
  chrome.downloads.onComplete,
  (item: chrome.downloads.DownloadItem) => {
    pending.delete(item.id);
    requestIds.delete(item.id);
  },
  "downloads.onComplete",
);

safeListen(
  chrome.downloads.onErased,
  (downloadId: number) => {
    pending.delete(downloadId);
    requestIds.delete(downloadId);
  },
  "downloads.onErased",
);

safeListen(
  chrome.action.onClicked,
  () => {
    void chrome.runtime.openOptionsPage();
  },
  "action.onClicked",
);
