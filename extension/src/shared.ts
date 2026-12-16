/**
 * 扩展侧共享常量与配置。
 *
 * 协议纪律：`Msg` 的取值必须与 `crates/hypernet-protocol/src/lib.rs`
 * 的 `native_messages` 模块逐字一致。Rust 侧是协议唯一真源（SSOT），
 * 此处仅为浏览器端镜像；修改时先改 Rust，再同步此处。
 */

export const NATIVE_HOST = "com.hypernet.bridge";

export const Msg = {
  // 扩展 → Bridge
  ProbeSize: "probeSize",
  TakeOver: "takeOver",
  QueryStatus: "queryStatus",
  Cancel: "cancel",
  // v4.56 R-06：Core 重启后查询文件是否已落盘（Bridge 本地只读）
  CheckFile: "checkFile",
  // Bridge → 扩展
  Size: "size",
  Accepted: "accepted",
  Rejected: "rejected",
  Progress: "progress",
  Completed: "completed",
  Failed: "failed",
  FileStatus: "fileStatus",
} as const;

/**
 * 产品接管阈值默认值：100 MiB。
 *
 * 注意：这是 HyperNet 的产品决策，不是浏览器 Parallel downloading 的
 * 启用阈值。Chromium 的并行下载下限由浏览器版本与 Finch 实验决定，
 * 本扩展不硬编码、不推断其开关状态、不做"是否生效"的二元断言。
 */
export const DEFAULT_THRESHOLD_BYTES = 100 * 1024 * 1024;

export interface Settings {
  enabled: boolean;
  thresholdBytes: number;
}

export async function loadSettings(): Promise<Settings> {
  // v4.82（R4-07）：storage.get 可 reject（扩展更新、配额/权限异常）。
  // 旧实现直接抛出，导致 capture 拒绝且无回退；设置读取失败不应阻断下载。
  let values: Record<string, unknown> = {};
  try {
    values = (await chrome.storage.local.get(["enabled", "thresholdBytes"])) ?? {};
  } catch {
    values = {};
  }
  const rawEnabled = values["enabled"];
  const rawThreshold = values["thresholdBytes"];
  return {
    enabled: typeof rawEnabled === "boolean" ? rawEnabled : true,
    thresholdBytes:
      typeof rawThreshold === "number" && Number.isFinite(rawThreshold) && rawThreshold > 0
        ? rawThreshold
        : DEFAULT_THRESHOLD_BYTES,
  };
}

/**
 * 接管判定：阈值一律来自配置，决策函数内不写死任何字节数。
 * `totalBytes <= 0` 表示来源未知，不构成接管依据。
 */
export function shouldTakeOver(totalBytes: number, thresholdBytes: number): boolean {
  return totalBytes > 0 && totalBytes >= thresholdBytes;
}

// ---------------------------------------------------------------------------
// 诊断日志：写入 chrome.storage.local，供选项页展示以定位决策链断点。
// 仅在排障期保留；每条带时间，最多 100 条，避免无限增长。
// ---------------------------------------------------------------------------

export interface DiagnosticEntry {
  time: string;
  event: string;
  detail: string;
}

/** 当前活动下载任务（takeOver 成功后记录，完成/失败后清除）。 */
export interface ActiveTask {
  taskId: string;
  filename: string;
  url: string;
  startedAt: string;
}

const DIAG_KEY = "diagnostics";
const DIAG_LIMIT = 100;

export async function diag(event: string, detail: string): Promise<void> {
  try {
    const values = await chrome.storage.local.get([DIAG_KEY]);
    const existing = Array.isArray(values[DIAG_KEY]) ? (values[DIAG_KEY] as DiagnosticEntry[]) : [];
    const entry: DiagnosticEntry = {
      time: new Date().toISOString().slice(11, 23),
      event,
      detail,
    };
    await chrome.storage.local.set({
      [DIAG_KEY]: [...existing, entry].slice(-DIAG_LIMIT),
    });
  } catch {
    // 诊断不可写入时不影响主流程。
  }
}

export async function clearDiagnostics(): Promise<void> {
  await chrome.storage.local.set({ [DIAG_KEY]: [] });
}
