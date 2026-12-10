/**
 * MV3 Service Worker：下载捕获与分流决策。
 *
 * 主路径：onCreated → HEAD 预检（Content-Length）→ 按配置阈值决定取消/放行。
 * 降级路径：HEAD 不可用（无 host 权限 / CORS / 无长度）→ onChanged 等待
 *           totalBytes > 0 后再决策。
 *
 * 边界：扩展只做"是否接管"的判断，不做下载；接管后由 Native Messaging
 *       转交 Bridge → Core 的 Range 分块引擎。
 */

import { Msg, NATIVE_HOST, diag, loadSettings, shouldTakeOver } from "./shared.js";

/**
 * 安全注册：单个 API 名称偏差或浏览器不支持时只跳过该监听器并留下告警，
 * 不再让整个 Service Worker 注册失败（Status code 15 的根因即此类链式崩溃）。
 */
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

interface HeadProbe {
  bytes: number | null;
  supportsRange: boolean;
  finalUrl: string;
}

const pending = new Map<number, PendingItem>();
const decided = new Set<number>();

/**
 * 扩展侧 HEAD 预检。MV3 授予 host 权限后，Service Worker 的 fetch 不受
 * CORS 限制；未授权时 fetch 会抛错，返回 null 触发降级路径。
 * cookies 本骨架不读取（需单独授权），以 credentials: "omit" 明确表达。
 */
async function probeHead(url: string): Promise<HeadProbe | null> {
  try {
    const response = await fetch(url, {
      method: "HEAD",
      redirect: "follow",
      credentials: "omit",
      cache: "no-store",
    });
    if (!response.ok) {
      await diag("HEAD", `HTTP ${response.status} ${response.statusText} — ${url}`);
      return null;
    }

    const rawLength = response.headers.get("content-length");
    const parsed = rawLength === null ? Number.NaN : Number(rawLength);
    const acceptRanges = (response.headers.get("accept-ranges") ?? "").toLowerCase();
    const result: HeadProbe = {
      bytes: Number.isFinite(parsed) && parsed > 0 ? parsed : null,
      supportsRange: acceptRanges.includes("bytes"),
      // 重定向链末端的 URL 才是分块判定的依据；此处如实透出，供后续协议使用。
      finalUrl: response.url || url,
    };
    await diag(
      "HEAD",
      `bytes=${result.bytes ?? "null"} range=${result.supportsRange} final=${result.finalUrl}`,
    );
    return result;
  } catch (error) {
    await diag("HEAD", `异常 ${String(error)} — ${url}`);
    return null;
  }
}

/** 每次连接 Native Host 都是短生命周期：发一条消息即断开。 */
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
 * 决策：去重后按配置阈值判断。低于阈值直接放行浏览器原生下载，
 * 不做任何"并行下载是否生效"的断言；达到阈值才取消并转交 Bridge。
 */
async function decide(downloadId: number, totalBytes: number): Promise<void> {
  if (decided.has(downloadId)) return;
  decided.add(downloadId);

  const cached = pending.get(downloadId);
  if (!cached) {
    await diag("DECIDE", `id=${downloadId} 跳过：pending 已清空`);
    return;
  }
  let item = cached;

  // QiYouInstaller 实测：onCreated 的 filename 为空字符串，但 URL 与大小有效。
  // 决策前再查一次下载项，尽量拿到浏览器已确定的文件名；Bridge 侧另有 URL 兜底。
  if (!item.filename) {
    try {
      const [latest] = await chrome.downloads.search({ id: downloadId });
      if (latest) {
        item = {
          ...item,
          url: latest.url || item.url,
          filename: latest.filename || item.filename,
          referrer: latest.referrer ?? item.referrer,
        };
        await diag("DECIDE", `id=${downloadId} 补全 filename=${item.filename || "<empty>"}`);
      }
    } catch (error) {
      await diag("DECIDE", `id=${downloadId} search 补全失败：${String(error)}`);
    }
  }
  pending.delete(downloadId);

  const settings = await loadSettings();
  const takeOver = settings.enabled && shouldTakeOver(totalBytes, settings.thresholdBytes);
  await diag(
    "DECIDE",
    `id=${downloadId} bytes=${totalBytes} threshold=${settings.thresholdBytes} enabled=${settings.enabled} → ${takeOver ? "接管" : "放行"}`,
  );
  if (!takeOver) return;

  try {
    await chrome.downloads.cancel(downloadId);
    await diag("CANCEL", `id=${downloadId} 原生下载已取消`);
  } catch (error) {
    await diag("CANCEL", `id=${downloadId} 取消失败：${String(error)}`);
    return;
  }

  try {
    const reply = await sendToBridge({
      type: Msg.TakeOver,
      url: item.url,
      filename: item.filename,
      referrer: item.referrer,
      totalBytes,
      // headers/cookies 需额外授权，骨架阶段不采集；由后续步骤按信任边界补齐。
    });
    if (reply["type"] === Msg.Accepted && typeof reply["taskId"] === "string") {
      const task = {
        taskId: reply["taskId"] as string,
        filename: item.filename,
        url: item.url,
        startedAt: new Date().toISOString(),
      };
      await chrome.storage.local.set({ activeTask: task });
      await diag("BRIDGE", `id=${downloadId} 接管成功 task=${task.taskId}`);
    } else if (reply["type"] === Msg.Rejected) {
      await diag(
        "BRIDGE",
        `id=${downloadId} 被拒绝：${String(reply["reason"] ?? "未知原因")}`,
      );
    } else {
      await diag("BRIDGE", `id=${downloadId} takeOver 已发送`);
    }
  } catch (error) {
    await diag("BRIDGE", `id=${downloadId} 发送失败：${String(error)}`);
    console.warn("[HyPerNet] native host unavailable:", error);
  }
}

safeListen(
  chrome.downloads.onCreated,
  (item: chrome.downloads.DownloadItem) => {
    void diag("CREATED", `id=${item.id} url=${item.url} total=${item.totalBytes ?? "unknown"}`);
    pending.set(item.id, {
      url: item.url,
      filename: item.filename,
      referrer: item.referrer ?? "",
    });

    void (async () => {
      const probe = await probeHead(item.url);
      if (probe !== null && probe.bytes !== null) {
        await decide(item.id, probe.bytes);
      } else {
        // HEAD 不可用：保留 pending，交给 onChanged 降级路径。
        await diag("FALLBACK", `id=${item.id} HEAD 无长度，等待 onChanged`);
      }
    })();
  },
  "downloads.onCreated",
);

safeListen(
  chrome.downloads.onChanged,
  (delta: chrome.downloads.DownloadDelta) => {
    const current = delta.totalBytes?.current;
    if (current === undefined || current <= 0) return;
    if (!pending.has(delta.id)) return;
    void diag("CHANGED", `id=${delta.id} totalBytes=${current}`);
    void decide(delta.id, current);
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
