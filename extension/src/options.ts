/** 选项页：阈值/开关配置、host 权限引导、调试信息。 */

import { clearDiagnostics, diag, loadSettings, type DiagnosticEntry } from "./shared.js";

/** host 权限须在有用户手势的上下文中申请（MV3 硬约束）。 */
const HOST_ORIGINS = ["http://*/*", "https://*/*"];
const FLAGS_URL = "chrome://flags/#parallel-downloading";

const enabledInput = document.getElementById("enabled") as HTMLInputElement;
const thresholdInput = document.getElementById("threshold") as HTMLInputElement;
const statusEl = document.getElementById("status") as HTMLParagraphElement;
const permEl = document.getElementById("perm") as HTMLParagraphElement;
const extIdEl = document.getElementById("ext-id") as HTMLElement;
const diagView = document.getElementById("diag-view") as HTMLPreElement;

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
