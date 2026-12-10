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
    console.warn(`[HyPerNet] ${label} unavailable; listener skipped`);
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

/** 从 URL 推导文件名：仅作 Core 兜底前的二次保险，Bridge 侧另有同款清洗。 */
function filenameFromUrl(url: string): string {
  try {
    const path = new URL(url).pathname;
    const tail = decodeURIComponent(path.split("/").pop() ?? "");
    return tail.replace(/[<>:"|?*\\/\u0000-\u001f]/g, "_").trim().slice(0, 180);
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

/** 每次 Native Host 连接都是短生命周期：发一条消息即断开。 */
function sendToBridge(message: Record<string, unknown>): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const port = chrome.runtime.connectNative(NATIVE_HOST);
    let settled = false;

    port.onMessage.addListener((reply) => {
      if (settled) return;
      settled = true;
      port.disconnect();
      resolve(reply as Record<string, unknown>);
    });

    port.onDisconnect.addListener(() => {
      if (settled) return;
      settled = true;
      reject(new Error(chrome.runtime.lastError?.message ?? "native host disconnected"));
    });

    port.postMessage(message);
  });
}

/**
 * 接管全流程。返回 true 表示浏览器副本已被取消且 Core 已受理；
 * 返回 false 表示放行浏览器原生下载（调用方据此调用 suggest()）。
 */
async function capture(item: chrome.downloads.DownloadItem): Promise<boolean> {
  if (inflight.has(item.id) || decided.has(item.id)) return false;
  inflight.add(item.id);
  try {
    const url = item.finalUrl || item.url;
    if (!/^https?:\/\//i.test(url)) {
      await diag("CAPTURE", `id=${item.id} 非 HTTP(S)，放行`);
      return false;
    }

    let filename = item.filename || "";
    if (!filename) {
      const [latest] = await chrome.downloads.search({ id: item.id }).catch(() => []);
      filename = latest?.filename || filenameFromUrl(url);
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
        cookies: ctx.cookies,
        userAgent: ctx.userAgent,
      });
      if (reply["type"] === Msg.Accepted && typeof reply["taskId"] === "string") {
        await chrome.storage.local.set({
          activeTask: {
            taskId: reply["taskId"],
            filename,
            url,
            startedAt: new Date().toISOString(),
          },
        });
        await diag("BRIDGE", `id=${item.id} 接管成功 task=${reply["taskId"]}`);
        return true;
      }
      await diag(
        "BRIDGE",
        `id=${item.id} 被拒绝：${String(reply["reason"] ?? "未知原因")}`,
      );
      return false;
    } catch (error) {
      await diag("BRIDGE", `id=${item.id} 发送失败：${String(error)}`);
      console.warn("[HyPerNet] native host unavailable:", error);
      return false;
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
    void capture(item).then((taken) => {
      if (!taken) suggest();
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
    void capture(item);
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
  },
  "downloads.onComplete",
);

safeListen(
  chrome.downloads.onErased,
  (downloadId: number) => {
    pending.delete(downloadId);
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
