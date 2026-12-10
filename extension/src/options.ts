/** 选项页：阈值/开关配置、host 权限引导、调试信息。 */

import {
  clearDiagnostics,
  diag,
  loadSettings,
  Msg,
  NATIVE_HOST,
  type ActiveTask,
  type DiagnosticEntry,
} from "./shared.js";

/** host 权限须在有用户手势的上下文中申请（MV3 硬约束）。 */
const HOST_ORIGINS = ["http://*/*", "https://*/*"];
const FLAGS_URL = "chrome://flags/#parallel-downloading";

const enabledInput = document.getElementById("enabled") as HTMLInputElement;
const thresholdInput = document.getElementById("threshold") as HTMLInputElement;
const statusEl = document.getElementById("status") as HTMLParagraphElement;
const permEl = document.getElementById("perm") as HTMLParagraphElement;
const extIdEl = document.getElementById("ext-id") as HTMLElement;
const diagView = document.getElementById("diag-view") as HTMLPreElement;
const taskView = document.getElementById("task-view") as HTMLDivElement;

function bytesToMiB(bytes: number): number {
  return Math.round(bytes / (1024 * 1024));
}

function MiBtoBytes(mib: number): number {
  return Math.round(mib * 1024 * 1024);
}

function renderDiagnostics(entries: DiagnosticEntry[]): void {
  diagView.textContent =
    entries.length === 0
      ? "（暂无记录）"
      : entries.map((e) => `${e.time}  ${e.event.padEnd(8)}  ${e.detail}`).join("\n");
}

async function refreshDiagnostics(): Promise<void> {
  const values = await chrome.storage.local.get(["diagnostics"]);
  const entries = Array.isArray(values["diagnostics"])
    ? (values["diagnostics"] as DiagnosticEntry[])
    : [];
  renderDiagnostics(entries);
}

void (async () => {
  const settings = await loadSettings();
  enabledInput.checked = settings.enabled;
  thresholdInput.value = String(bytesToMiB(settings.thresholdBytes));
  extIdEl.textContent = chrome.runtime.id;

  const granted = await chrome.permissions.contains({ origins: HOST_ORIGINS });
  permEl.textContent = granted ? "已授权" : "未授权";

  await refreshDiagnostics();
  chrome.storage.onChanged.addListener(() => void refreshDiagnostics());
})();

document.getElementById("save")?.addEventListener("click", () => {
  const mib = Number(thresholdInput.value);
  if (!Number.isFinite(mib) || mib <= 0) {
    statusEl.textContent = "请输入大于 0 的阈值";
    return;
  }
  void chrome.storage.local
    .set({ enabled: enabledInput.checked, thresholdBytes: MiBtoBytes(mib) })
    .then(() => {
      statusEl.textContent = "已保存";
    });
});

document.getElementById("grant")?.addEventListener("click", () => {
  // 此调用位于 click 处理器内，满足用户手势要求。
  void chrome.permissions.request({ origins: HOST_ORIGINS }).then((granted) => {
    permEl.textContent = granted ? "已授权" : "未授权（可稍后在站点信息中单独授权）";
  });
});

// 扩展不能直接打开 chrome:// URL，故提供复制地址而非无效跳转按钮。
document.getElementById("copy-flags")?.addEventListener("click", () => {
  void navigator.clipboard.writeText(FLAGS_URL).then(() => {
    statusEl.textContent = "地址已复制，请粘贴到地址栏";
  });
});

document.getElementById("diag-clear")?.addEventListener("click", () => {
  void clearDiagnostics().then(() => {
    void diag("OPTIONS", "诊断日志已清空");
    statusEl.textContent = "诊断日志已清空";
  });
});

// ---------------------------------------------------------------------------
// 下载进度：轮询 queryStatus（经 Native Messaging 短连接 → Bridge → Core）。
// ---------------------------------------------------------------------------

interface StatusReply {
  type?: string;
  taskId?: string;
  downloaded?: number;
  total?: number | null;
  speed?: number;
  path?: string | null;
  reason?: string;
  code?: string;
}

function fmtBytes(n: number): string {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(0)} KB`;
  return `${n} B`;
}

function queryBridge(message: Record<string, unknown>): Promise<StatusReply> {
  return new Promise((resolve, reject) => {
    const port = chrome.runtime.connectNative(NATIVE_HOST);
    let settled = false;
    port.onMessage.addListener((reply) => {
      if (settled) return;
      settled = true;
      port.disconnect();
      resolve(reply as StatusReply);
    });
    port.onDisconnect.addListener(() => {
      if (settled) return;
      settled = true;
      reject(new Error(chrome.runtime.lastError?.message ?? "native host disconnected"));
    });
    port.postMessage(message);
  });
}

async function pollTask(): Promise<void> {
  const values = await chrome.storage.local.get(["activeTask"]);
  const task = values["activeTask"] as ActiveTask | undefined;
  if (!task) {
    taskView.textContent = "（无活动任务）";
    return;
  }

  try {
    const reply = await queryBridge({ type: Msg.QueryStatus, taskId: task.taskId });
    if (reply.type === Msg.Progress) {
      const done = reply.downloaded ?? 0;
      const total = reply.total ?? 0;
      const pct = total > 0 ? Math.round((done / total) * 100) : 0;
      const speed = reply.speed ?? 0;
      taskView.textContent =
        `${task.filename}\n` +
        `${fmtBytes(done)} / ${fmtBytes(total)}（${pct}%）  ${fmtBytes(speed)}/s\n` +
        `task=${task.taskId}`;
    } else if (reply.type === Msg.Completed) {
      taskView.textContent = `已完成：${reply.path ?? task.filename}`;
      await chrome.storage.local.remove(["activeTask"]);
    } else if (reply.type === Msg.Failed) {
      taskView.textContent = `失败：${reply.reason ?? "未知原因"}`;
      await chrome.storage.local.remove(["activeTask"]);
    } else {
      taskView.textContent = `任务 ${task.taskId} 状态未知（${reply.type ?? "?"}）`;
    }
  } catch (error) {
    taskView.textContent = `查询失败（Core 未运行？）：${String(error)}`;
  }
}

void (async () => {
  await pollTask();
  setInterval(() => void pollTask(), 2000);
})();
